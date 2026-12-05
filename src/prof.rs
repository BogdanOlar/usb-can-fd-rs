//! Profiling, behind the `prof` feature (off by default): where the CPU time goes, logged once a second while the
//! CAN channels are busy.
//!
//! - CPU time and polls per task, and idle time: `embassy-executor`'s `trace` hooks, timed with the DWT cycle counter.
//!   Interrupts count towards whatever they interrupt.
//! - Time in each interrupt handler: [`IsrStart`] and [`IsrEnd`] around the HAL's handlers (`bind_interrupts!` in
//!   `main.rs`).
//! - PC sampling ([`PC_SAMPLING`], off unless changed here): SysTick at ~8 kHz stores the interrupted PC, LR and R2,
//!   from the first CAN interrupt until the buffer is full; the samples are then logged once (`pcs <chunk> [...]`).
//!   Map them to code with `addr2line -e <elf> -f -i -C <addr>...`. LR is the caller for leaf functions such as
//!   `memcpy`, R2 its length.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use defmt::info;
use embassy_executor::Spawner;
use lpc54616_hal::interrupt::typelevel::{Handler, Interrupt};

/// Whether SysTick samples the PC (it costs ~1 % of the CPU, and logging the samples disturbs what runs then).
const PC_SAMPLING: bool = false;
/// Cycles between samples: ~8 kHz at 180 MHz (~7 kHz at 160 MHz), an odd period so it doesn't lock onto periodic work.
const SAMPLE_PERIOD: u32 = 22_501;
/// Words of samples: three per sample.
const SAMPLES_N: usize = 4095;
/// The core clock, for cycles to microseconds.
const CORE_MHZ: u32 = crate::CORE_HZ / 1_000_000;

/// Turns the cycle counter (and the sampler) on, and starts the report task.
pub fn start(spawner: Spawner) {
    // SAFETY: the DCB, DWT and SysTick aren't used elsewhere in this firmware.
    let mut cp = unsafe { cortex_m::Peripherals::steal() };
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();
    if PC_SAMPLING {
        cp.SYST
            .set_clock_source(cortex_m::peripheral::syst::SystClkSource::Core);
        cp.SYST.set_reload(SAMPLE_PERIOD - 1);
        cp.SYST.clear_current();
        cp.SYST.enable_interrupt();
        cp.SYST.enable_counter();
    }
    spawner.spawn(task().unwrap());
}

fn now() -> u32 {
    cortex_m::peripheral::DWT::cycle_count()
}

fn add(a: &AtomicU32, v: u32) {
    a.fetch_add(v, Ordering::Relaxed);
}

// ==== Executor trace hooks ===========================================================================================

static IDLE: AtomicU32 = AtomicU32::new(0);
static IDLE_START: AtomicU32 = AtomicU32::new(0);
static EXEC_START: AtomicU32 = AtomicU32::new(0);
const SLOTS: usize = 10;
/// Task IDs in spawn order.
static IDS: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];
static BUSY: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];
static POLLS: [AtomicU32; SLOTS] = [const { AtomicU32::new(0) }; SLOTS];

fn slot(id: u32) -> Option<usize> {
    IDS.iter().position(|s| s.load(Ordering::Relaxed) == id)
}

#[unsafe(no_mangle)]
fn _embassy_trace_poll_start(_executor_id: u32) {
    add(&IDLE, now().wrapping_sub(IDLE_START.load(Ordering::Relaxed)));
}

#[unsafe(no_mangle)]
fn _embassy_trace_executor_idle(_executor_id: u32) {
    IDLE_START.store(now(), Ordering::Relaxed);
}

#[unsafe(no_mangle)]
fn _embassy_trace_task_new(_executor_id: u32, task_id: u32) {
    if let Some(s) = IDS.iter().find(|s| s.load(Ordering::Relaxed) == 0) {
        s.store(task_id, Ordering::Relaxed);
    }
}

#[unsafe(no_mangle)]
fn _embassy_trace_task_end(_executor_id: u32, _task_id: u32) {}

#[unsafe(no_mangle)]
fn _embassy_trace_task_exec_begin(_executor_id: u32, _task_id: u32) {
    EXEC_START.store(now(), Ordering::Relaxed);
}

#[unsafe(no_mangle)]
fn _embassy_trace_task_exec_end(_executor_id: u32, task_id: u32) {
    if let Some(i) = slot(task_id) {
        add(&BUSY[i], now().wrapping_sub(EXEC_START.load(Ordering::Relaxed)));
        add(&POLLS[i], 1);
    }
}

#[unsafe(no_mangle)]
fn _embassy_trace_task_ready_begin(_executor_id: u32, _task_id: u32) {}

// ==== Interrupt timing ===============================================================================================

// The interrupts share one priority, so they don't nest.
static ISR_START: AtomicU32 = AtomicU32::new(0);
static ISR: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
static ISR_N: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
/// A CAN interrupt has happened (starts the PC sampler).
static CAN_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Bound before the HAL's handler: starts the clock.
pub struct IsrStart;

/// Bound after the HAL's handler: counts the time for interrupt `K` (0 USB, 1 CAN0, 2 CAN1).
pub struct IsrEnd<const K: usize>;

impl<I: Interrupt> Handler<I> for IsrStart {
    unsafe fn on_interrupt() {
        ISR_START.store(now(), Ordering::Relaxed);
    }
}

impl<I: Interrupt, const K: usize> Handler<I> for IsrEnd<K> {
    unsafe fn on_interrupt() {
        add(&ISR[K], now().wrapping_sub(ISR_START.load(Ordering::Relaxed)));
        add(&ISR_N[K], 1);
        if K != 0 {
            CAN_ACTIVE.store(true, Ordering::Relaxed);
        }
    }
}

// ==== PC sampling ====================================================================================================

static mut SAMPLES: [u32; SAMPLES_N] = [0; SAMPLES_N];
static SAMPLE_I: AtomicUsize = AtomicUsize::new(0);

// SysTick: passes the exception frame (on MSP or PSP) to `sample`.
core::arch::global_asm!(
    ".section .text.SysTick,\"ax\",%progbits",
    ".global SysTick",
    ".type SysTick,%function",
    ".thumb_func",
    "SysTick:",
    "tst lr, #4",
    "ite eq",
    "mrseq r0, msp",
    "mrsne r0, psp",
    "b {sample}",
    sample = sym sample,
);

extern "C" fn sample(frame: *const u32) {
    if !CAN_ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let i = SAMPLE_I.load(Ordering::Relaxed);
    if i < SAMPLES_N {
        // SAFETY: the exception frame is r0-r3, r12, lr, pc, xpsr; only this handler writes SAMPLES before it's
        // full, and `dump_samples` reads it only then.
        unsafe {
            let s = (&raw mut SAMPLES).cast::<u32>().add(i);
            s.write_volatile(frame.add(6).read_volatile());
            s.add(1).write_volatile(frame.add(5).read_volatile());
            s.add(2).write_volatile(frame.add(2).read_volatile());
        }
        SAMPLE_I.store(i + 3, Ordering::Relaxed);
    }
}

async fn dump_samples() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if SAMPLE_I.load(Ordering::Relaxed) < SAMPLES_N || DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    // SAFETY: full: the sampler no longer writes it.
    let samples = unsafe { core::slice::from_raw_parts((&raw const SAMPLES).cast::<u32>(), SAMPLES_N) };
    for (i, chunk) in samples.chunks(63).enumerate() {
        info!("pcs {} {=[?]}", i, chunk);
        embassy_time::Timer::after_millis(20).await;
    }
    info!("pcs done");
}

// ==== Report =========================================================================================================

#[embassy_executor::task]
async fn task() -> ! {
    let mut t = embassy_time::Ticker::every(embassy_time::Duration::from_secs(1));
    let mut start = now();
    loop {
        t.next().await;
        let end = now();
        report(end.wrapping_sub(start));
        start = end;
        dump_samples().await;
    }
}

/// Logs the totals since the last call (`elapsed` cycles), if there was CAN traffic; then starts over.
fn report(elapsed: u32) {
    let take = |a: &AtomicU32| a.swap(0, Ordering::Relaxed);
    let us = |c: u32| c / CORE_MHZ;
    let idle = take(&IDLE);
    let busy: [u32; SLOTS] = core::array::from_fn(|i| us(take(&BUSY[i])));
    let polls: [u32; SLOTS] = core::array::from_fn(|i| take(&POLLS[i]));
    let isr: [u32; 3] = core::array::from_fn(|i| us(take(&ISR[i])));
    let isr_n: [u32; 3] = core::array::from_fn(|i| take(&ISR_N[i]));
    if isr_n[1] == 0 && isr_n[2] == 0 {
        return;
    }
    info!(
        "prof {} ms: idle {} us; per task (spawn order) busy us {} polls {}; ISR (USB, CAN0, CAN1) us {} n {}",
        us(elapsed) / 1000,
        us(idle),
        busy,
        polls,
        isr,
        isr_n
    );
}

//! One task per CAN channel, shared by the host interfaces.
//!
//! The task owns its M_CAN: it builds a `Can` when the channel starts and drops it to stop or reconfigure. The host
//! interface talks to it through the channel's [`Chan`]:
//! - [`Chan::control`] (waits for the result) or [`Chan::post`] (doesn't: for USB control requests): configure,
//!   start, stop, clear, status;
//! - [`Chan::tx`]: frames to send. While it's full the interface stops reading USB, so the host waits (NAKs);
//! - [`Chan::events`]: what happened, for the interface's IN endpoint: received frames, echoes, dropped frames, bus
//!   state changes, bus errors;
//! - [`Chan::bus_status`]: the bus state and error counters, kept up to date by the task;
//! - [`Chan::take_lost`]: how many received frames were lost since the last call.
//!
//! Sending: at most [`MAX_IN_FLIGHT`] frames are in the M_CAN at once, each written with a marker, so that what
//! became of it can be matched: sent and ACKed (its transmit event: echo), or left unsent (dropped, with the reason).
//! A frame with a tag ([`TxRequest::tag`]) gets an [`Event::Echo`] or an [`Event::Dropped`]; one without, nothing.
//! - If no frame in flight makes progress for [`ACK_TIMEOUT`] (nobody ACKs it), all frames in flight are cancelled:
//!   dropped, reason [`DropReason::AckTimeout`]. The controller stays on the bus.
//! - One-shot ([`Config::one_shot`]): a frame whose one attempt fails is dropped, reason [`DropReason::Failed`].
//! - Bus-off: the frames in flight are cancelled (dropped, reason [`DropReason::BusOff`]), no new ones are written,
//!   and recovery starts after [`BUS_OFF_DELAY`]. The M_CAN then waits for 129 x 11 recessive bits itself, and the
//!   bus state goes back to error active ([`Event::State`]).
//!
//! The event queue keeps room for echoes and dropped frames ([`EVENT_RESERVE`]): received frames, state changes and
//! bus errors are only queued while more is free. Received frames that don't fit are counted as lost.

use core::cell::Cell;
use core::future::poll_fn;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use core::task::Poll;

use defmt::{debug, info, warn};
use embassy_futures::select::{Either, Either4, select, select4};
use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::{Channel, TrySendError};
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use lpc54616_hal::Peri;
use lpc54616_hal::can::{
    self, BitTiming, BusState, Can, DataPhase, ErrorCounters, ExtendedId, Frame, Id, MessageRam, OperatingMode,
    ProtocolErrors, StandardId, Tdc, TxOutcome,
};
use lpc54616_hal::interrupt::typelevel::Binding;

/// CAN clock, the main clock divided by a whole number: the bit timings the host sends are for it. 60 MHz
/// (180 MHz / 3), or 80 MHz (160 MHz / 2) with `gs-usb-cangaroo-compat`, a clock cangaroo has bit timings for.
#[cfg(not(feature = "gs-usb-cangaroo-compat"))]
pub const CAN_CLOCK_HZ: u32 = 60_000_000;
#[cfg(feature = "gs-usb-cangaroo-compat")]
pub const CAN_CLOCK_HZ: u32 = 80_000_000;
const _: () = core::assert!(crate::CORE_HZ.is_multiple_of(CAN_CLOCK_HZ));
/// Frames in the M_CAN at once.
pub const MAX_IN_FLIGHT: usize = 4;
/// Frames in flight that make no progress this long are dropped.
pub const ACK_TIMEOUT: Duration = Duration::from_secs(1);
/// After bus-off, the wait before recovery starts, so that a broken bus isn't hammered.
pub const BUS_OFF_DELAY: Duration = Duration::from_millis(100);

/// Frames waiting to be sent, per channel.
const TX_QUEUE: usize = 16;
/// Events waiting for the host, per channel.
const EVENT_QUEUE: usize = 64;
/// Room in the event queue kept for echoes and dropped-frame reports (`gs_usb` keeps at most 10 frames in flight per
/// channel).
pub const EVENT_RESERVE: usize = 16;
/// Control requests waiting, per channel.
const CTRL_QUEUE: usize = 4;

type Mutex = CriticalSectionRawMutex;

/// Bit timing in time quanta of the CAN clock ([`CAN_CLOCK_HZ`]).
#[derive(Copy, Clone, defmt::Format)]
pub struct Timing {
    /// Prescaler.
    pub brp: u16,
    /// Synchronization jump width.
    pub sjw: u16,
    /// Propagation + phase segment 1.
    pub tseg1: u16,
    /// Phase segment 2.
    pub tseg2: u16,
}

/// A channel's configuration.
#[derive(Copy, Clone, defmt::Format)]
pub struct Config {
    /// Arbitration phase (and whole classic frames).
    pub nominal: Timing,
    /// CAN FD data phase; `None` = classic CAN only.
    pub data: Option<Timing>,
    /// Receive only: no ACKs, no error frames, nothing sent. With `loopback`: internal loopback.
    pub listen_only: bool,
    /// Sent frames are also received. Alone: external loopback (they go out on the bus too); with `listen_only`:
    /// internal loopback (nothing reaches the bus).
    pub loopback: bool,
    /// CAN FD frames in the non-ISO format.
    pub non_iso: bool,
    /// One attempt per frame, no retransmission.
    pub one_shot: bool,
    /// Report protocol errors ([`Event::BusError`]).
    pub bus_errors: bool,
}

/// What the host interface asks of a channel.
#[derive(defmt::Format)]
pub enum Ctrl {
    /// Configure (off the bus until `Start`).
    Init(Config),
    /// Go on the bus with the configuration (nothing happens without one).
    Start,
    /// Off the bus; frames not sent yet are dropped. The configuration stays.
    Reset,
    /// Drop the frames not sent yet; stays on the bus.
    #[cfg_attr(not(feature = "wscanfd"), allow(dead_code))]
    Clear,
    /// Off the bus, configuration forgotten.
    #[cfg_attr(not(feature = "wscanfd"), allow(dead_code))]
    Close,
    /// Counters and protocol status.
    #[cfg_attr(not(feature = "wscanfd"), allow(dead_code))]
    Status,
}

/// The answer to a [`Ctrl`].
#[derive(Copy, Clone, defmt::Format)]
pub enum Response {
    /// Done.
    Done,
    /// For `Status`.
    Status(Status),
}

/// A channel's status.
#[derive(Copy, Clone, defmt::Format)]
pub struct Status {
    /// The configuration, if one is set.
    pub config: Option<Config>,
    /// On the bus.
    pub started: bool,
    /// Frames received since the configuration was set.
    pub rx: u32,
    /// Frames sent and ACKed since the configuration was set.
    pub tx: u32,
    /// The M_CAN's protocol status register (0 while not on the bus).
    pub psr: u32,
}

/// A frame to send.
pub struct TxRequest {
    /// The frame.
    pub frame: Frame,
    /// `Some`: report what becomes of it ([`Event::Echo`] or [`Event::Dropped`], with this tag).
    pub tag: Option<u32>,
}

/// Why a frame was dropped.
#[derive(Copy, Clone, PartialEq, Eq, defmt::Format)]
pub enum DropReason {
    /// Nobody ACKed it within [`ACK_TIMEOUT`].
    AckTimeout,
    /// The controller went bus-off.
    BusOff,
    /// One-shot: its one attempt failed (no ACK, an error, or lost arbitration).
    Failed,
}

/// What an echo or a dropped-frame report keeps of its frame: the whole frame for `wscanfd` (its echo records carry
/// it).
#[cfg(feature = "wscanfd")]
pub type Sent = Frame;

/// What an echo or a dropped-frame report keeps of its frame: for `gs-usb`, only whether it was a CAN FD frame (the
/// driver keeps its own copy and reads only the echo's header). Keeps the frame's 76 bytes out of the in-flight list
/// and the event queue, which are copied several times per frame (with the frame: ~8 % fewer frames/s wherever the
/// CPU is the limit, measured 5 Dec 2026).
#[cfg(not(feature = "wscanfd"))]
#[derive(Copy, Clone)]
pub struct Sent {
    /// A CAN FD frame.
    pub fd: bool,
}

#[cfg(feature = "wscanfd")]
fn sent(frame: Frame) -> Sent {
    frame
}

#[cfg(not(feature = "wscanfd"))]
fn sent(frame: Frame) -> Sent {
    Sent { fd: frame.is_fd() }
}

/// Microseconds per [`Timestamp`] unit: the unit the host interface's protocol carries.
#[cfg(feature = "wscanfd")]
const TIMESTAMP_UNIT_US: u64 = 100;
#[cfg(not(feature = "wscanfd"))]
const TIMESTAMP_UNIT_US: u64 = 1;

/// A time on the `embassy-time` clock, in the host interface's unit and width: 32 bits of microseconds for `gs-usb`,
/// of 100 us for `wscanfd`. Half the size of an `Instant`, and 4-byte aligned: smaller events, fewer bytes copied per
/// frame.
#[derive(Copy, Clone)]
pub struct Timestamp(pub u32);

impl Timestamp {
    /// Now.
    pub fn now() -> Self {
        Self::at(Instant::now())
    }

    /// At `t`.
    pub fn at(t: Instant) -> Self {
        Self((t.as_micros() / TIMESTAMP_UNIT_US) as u32)
    }
}

/// Something for the host. `ts` is when the task saw it.
// `wscanfd` has records only for received frames and echoes; `gs-usb` reads everything.
#[cfg_attr(not(feature = "gs-usb"), allow(dead_code))]
pub enum Event {
    /// A frame received.
    Rx { frame: Frame, ts: Timestamp },
    /// A frame sent and ACKed.
    Echo { sent: Sent, tag: u32, ts: Timestamp },
    /// A frame that won't be sent.
    Dropped {
        sent: Sent,
        tag: u32,
        reason: DropReason,
        ts: Timestamp,
    },
    /// The bus state changed.
    State {
        state: BusState,
        counters: ErrorCounters,
        ts: Timestamp,
    },
    /// Protocol errors since the last report (only with [`Config::bus_errors`]).
    BusError {
        nominal: ProtocolErrors,
        data: ProtocolErrors,
        counters: ErrorCounters,
        ts: Timestamp,
    },
}

/// The bus state and error counters, as the channel task last saw them.
#[derive(Copy, Clone, Default, defmt::Format)]
pub struct BusStatus {
    /// `None` while the channel isn't on the bus.
    pub state: Option<BusState>,
    /// Transmit error counter.
    pub tec: u8,
    /// Receive error counter.
    pub rec: u8,
}

/// The interface between a channel task and the host interface.
pub struct Chan {
    /// Requests, and whether the requester waits for the response.
    ctrl: Channel<Mutex, (Ctrl, bool), CTRL_QUEUE>,
    response: Signal<Mutex, Response>,
    /// Frames to send.
    pub tx: Channel<Mutex, TxRequest, TX_QUEUE>,
    /// What happened, for the host.
    pub events: Channel<Mutex, Event, EVENT_QUEUE>,
    lost: AtomicU32,
    bus: BlockingMutex<Mutex, Cell<BusStatus>>,
    /// For the LED ([`crate::leds`]): a frame received or sent since the LED last looked.
    activity: AtomicBool,
    /// For the LED: a problem since the LED last looked (a frame dropped, protocol errors, received frames lost).
    trouble: AtomicBool,
}

impl Chan {
    const fn new() -> Self {
        Self {
            ctrl: Channel::new(),
            response: Signal::new(),
            tx: Channel::new(),
            events: Channel::new(),
            lost: AtomicU32::new(0),
            bus: BlockingMutex::new(Cell::new(BusStatus {
                state: None,
                tec: 0,
                rec: 0,
            })),
            activity: AtomicBool::new(false),
            trouble: AtomicBool::new(false),
        }
    }

    /// Asks the channel task to do `c` and waits for the result. One caller at a time.
    #[cfg_attr(not(feature = "wscanfd"), allow(dead_code))]
    pub async fn control(&self, c: Ctrl) -> Response {
        self.ctrl.send((c, true)).await;
        self.response.wait().await
    }

    /// Asks the channel task to do `c` without waiting (no response). `false` if too many requests are waiting.
    #[cfg_attr(not(feature = "gs-usb"), allow(dead_code))]
    pub fn post(&self, c: Ctrl) -> bool {
        self.ctrl.try_send((c, false)).is_ok()
    }

    /// Received frames lost since the last call (M_CAN RX FIFO overruns count as one).
    pub fn take_lost(&self) -> u32 {
        self.lost.swap(0, Ordering::Relaxed)
    }

    /// The bus state and error counters.
    #[cfg_attr(not(feature = "gs-usb"), allow(dead_code))]
    pub fn bus_status(&self) -> BusStatus {
        self.bus.lock(|b| b.get())
    }

    fn set_bus_status(&self, s: BusStatus) {
        self.bus.lock(|b| b.set(s));
    }

    fn count_lost(&self) {
        self.lost.fetch_add(1, Ordering::Relaxed);
        self.mark_trouble();
    }

    /// A frame was received or sent (for the LED). One store: cheap enough for every frame.
    pub fn mark_activity(&self) {
        self.activity.store(true, Ordering::Relaxed);
    }

    /// Something went wrong (for the LED).
    pub fn mark_trouble(&self) {
        self.trouble.store(true, Ordering::Relaxed);
    }

    /// Whether [`mark_activity`](Self::mark_activity) was called since the last call.
    pub fn take_activity(&self) -> bool {
        self.activity.swap(false, Ordering::Relaxed)
    }

    /// Whether [`mark_trouble`](Self::mark_trouble) was called since the last call.
    pub fn take_trouble(&self) -> bool {
        self.trouble.swap(false, Ordering::Relaxed)
    }

    /// Queues an event if more than [`EVENT_RESERVE`] is free; `false` if not.
    fn push(&self, ev: Event) -> bool {
        self.events.free_capacity() > EVENT_RESERVE && self.events.try_send(ev).is_ok()
    }

    /// Queues an echo or a dropped-frame report: may use the reserve, and waits if even that is full (the host isn't
    /// reading; losing it would leave the host waiting for this frame forever).
    async fn push_reserved(&self, ev: Event) {
        if let Err(TrySendError::Full(ev)) = self.events.try_send(ev) {
            self.events.send(ev).await;
        }
    }
}

/// The two channels: index 0 is the case's CAN1 (M_CAN0), 1 is CAN2 (M_CAN1).
pub static CHANNELS: [Chan; 2] = [Chan::new(), Chan::new()];

/// The message RAM, aligned so it can't cross a 64 KB boundary (the M_CAN addresses it with 16-bit offsets).
#[repr(C, align(4096))]
pub struct AlignedRam(pub MessageRam);
const _: () = core::assert!(core::mem::size_of::<MessageRam>() <= 4096);

impl AlignedRam {
    /// A new message RAM.
    pub const fn new() -> Self {
        Self(MessageRam::new())
    }
}

/// A frame from a host's request: classic (data or remote) or CAN FD. `None` if the fields don't make a frame.
pub fn make_frame(id: u32, extended: bool, rtr: bool, fd: bool, brs: bool, len: u8, data: &[u8]) -> Option<Frame> {
    let id: Id = if extended {
        ExtendedId::new(id)?.into()
    } else {
        StandardId::new(id as u16)?.into()
    };
    match (fd, rtr) {
        (true, _) => Frame::new_fd(id, &data[..len as usize], brs),
        (false, true) => Frame::new_remote(id, len),
        (false, false) => Frame::new(id, &data[..len as usize]),
    }
}

/// What the task remembers between `Can`s.
struct State {
    config: Option<Config>,
    started: bool,
    rx: u32,
    tx: u32,
}

impl State {
    fn status(&self, psr: u32) -> Status {
        Status {
            config: self.config,
            started: self.started,
            rx: self.rx,
            tx: self.tx,
            psr,
        }
    }
}

/// Runs channel `idx` forever.
pub async fn run<T: can::Instance>(
    idx: usize,
    mut instance: Peri<'static, T>,
    mut tx_pin: Peri<'static, impl can::TxPin<T>>,
    mut rx_pin: Peri<'static, impl can::RxPin<T>>,
    irqs: impl Binding<T::Interrupt0, can::InterruptHandler<T>> + 'static,
    ram: &'static mut AlignedRam,
) -> ! {
    let chan = &CHANNELS[idx];
    let name = idx + 1;
    let mut st = State {
        config: None,
        started: false,
        rx: 0,
        tx: 0,
    };
    loop {
        chan.set_bus_status(BusStatus::default());
        let (c, respond) = match (st.started, st.config) {
            (true, Some(config)) => match hal_config(&config) {
                None => {
                    warn!("CAN{}: bit timing out of range: {}, not starting", name, config);
                    st.started = false;
                    continue;
                }
                Some(hal) => {
                    let can = Can::new(
                        instance.reborrow(),
                        tx_pin.reborrow(),
                        rx_pin.reborrow(),
                        irqs,
                        &mut ram.0,
                        hal,
                    );
                    match can {
                        Ok(mut can) => {
                            info!("CAN{}: on the bus", name);
                            run_bus(name, chan, &mut can, &mut st, &config).await
                        }
                        Err(e) => {
                            warn!("CAN{}: configuration refused ({}): {}", name, e, config);
                            st.started = false;
                            continue;
                        }
                    }
                }
            },
            // Off the bus: wait for a request; frames to send are dropped.
            _ => match select(chan.ctrl.receive(), chan.tx.receive()).await {
                Either::First(c) => c,
                Either::Second(_) => {
                    debug!("CAN{}: not started, frame dropped", name);
                    continue;
                }
            },
        };
        // The `Can` is gone (or never was): frames in flight are lost.
        let r = match c {
            Ctrl::Init(config) => {
                info!("CAN{}: init {}", name, config);
                st = State {
                    config: Some(config),
                    started: false,
                    rx: 0,
                    tx: 0,
                };
                drain(chan);
                Response::Done
            }
            Ctrl::Start => {
                st.started = st.config.is_some();
                if !st.started {
                    warn!("CAN{}: start without init", name);
                }
                Response::Done
            }
            Ctrl::Reset => {
                info!("CAN{}: reset", name);
                st.started = false;
                drain(chan);
                Response::Done
            }
            Ctrl::Clear => {
                info!("CAN{}: clear", name);
                while chan.tx.try_receive().is_ok() {}
                Response::Done
            }
            Ctrl::Close => {
                st.started = false;
                st.config = None;
                drain(chan);
                Response::Done
            }
            Ctrl::Status => Response::Status(st.status(0)),
        };
        if respond {
            chan.response.signal(r);
        }
    }
}

/// Drops frames waiting to be sent, events waiting for the host and the lost-frame count.
fn drain(chan: &Chan) {
    while chan.tx.try_receive().is_ok() {}
    while chan.events.try_receive().is_ok() {}
    chan.take_lost();
}

/// A frame in flight.
struct InFlight {
    marker: u8,
    sent: Sent,
    tag: Option<u32>,
}

/// The bus state as the channel task tracks it.
struct Bus {
    state: BusState,
    /// Why the frames in flight were cancelled, until all of them are resolved.
    cancelled: Option<DropReason>,
    /// Bus-off: when recovery starts.
    recover_at: Option<Instant>,
}

impl Bus {
    /// Reports `errors` (lost frames, protocol errors, a state change). Returns true if the controller just went
    /// bus-off: the caller cancels the frames in flight.
    fn on_errors<T: can::Instance>(
        &mut self,
        name: usize,
        chan: &Chan,
        config: &Config,
        props: &can::Properties<'_, T, lpc54616_hal::Async>,
        errors: can::Errors,
    ) -> bool {
        let now = Instant::now();
        let ts = Timestamp::at(now);
        if errors.rx_overrun() {
            chan.count_lost();
            debug!("CAN{}: RX FIFO overrun", name);
        }
        let (nominal, data) = (errors.nominal_phase(), errors.data_phase());
        let protocol_errors = !(nominal.is_empty() && data.is_empty());
        if protocol_errors {
            chan.mark_trouble();
        }
        if config.bus_errors && protocol_errors {
            // Dropped when the queue is short of room: error storms mustn't push out frames.
            let counters = props.error_counters();
            chan.push(Event::BusError {
                nominal,
                data,
                counters,
                ts,
            });
        }
        if !errors.state_changed() {
            return false;
        }
        let state = props.bus_state();
        if state == self.state {
            return false;
        }
        let counters = props.error_counters();
        info!("CAN{}: {} (TEC {}, REC {})", name, state, counters.tx, counters.rx);
        self.state = state;
        // State changes are rare: they may use the reserve, but never wait.
        if chan.events.try_send(Event::State { state, counters, ts }).is_err() {
            warn!("CAN{}: event queue full, state change not reported", name);
        }
        if state == BusState::BusOff {
            self.recover_at = Some(now + BUS_OFF_DELAY);
            return true;
        }
        false
    }
}

/// On the bus until a control request needs the `Can` dropped; returns that request.
async fn run_bus<T: can::Instance>(
    name: usize,
    chan: &Chan,
    can: &mut Can<'_, T, lpc54616_hal::Async>,
    st: &mut State,
    config: &Config,
) -> (Ctrl, bool) {
    let can::Parts {
        tx: mut can_tx,
        rx: mut can_rx,
        tx_events: mut outcomes,
        properties: mut props,
    } = can.split();
    // Frames in the M_CAN, oldest first.
    let mut in_flight = InFlightList::new();
    let mut next_marker: u8 = 0;
    // When the frames in flight last made progress (the first was written, or one was resolved).
    let mut progress = Instant::now();
    let mut bus = Bus {
        state: props.bus_state(),
        cancelled: None,
        recover_at: None,
    };

    // Whether the bus status needs refreshing: after errors (counters up, state changes), and while the counters
    // aren't zero (each frame sent or received brings them down). At zero with no errors, nothing changes.
    let mut refresh = true;
    loop {
        if refresh {
            let counters = props.error_counters();
            chan.set_bus_status(BusStatus {
                state: Some(bus.state),
                tec: counters.tx,
                rec: counters.rx,
            });
            refresh = counters.tx != 0 || counters.rx != 0;
        }
        let room = in_flight.has_room() && bus.state != BusState::BusOff;
        let ack_deadline = (!in_flight.is_empty() && bus.cancelled.is_none()).then(|| progress + ACK_TIMEOUT);
        let deadline = match (ack_deadline, bus.recover_at) {
            (Some(a), Some(r)) => Some(a.min(r)),
            (a, r) => a.or(r),
        };
        let ev = select4(
            chan.ctrl.receive(),
            // Only that a frame waits: it's taken below, so it isn't moved through the select's result as well.
            poll_fn(|cx| {
                if room {
                    chan.tx.poll_ready_to_receive(cx)
                } else {
                    Poll::Pending
                }
            }),
            // Also only that a frame waits: it's read in place below, straight from the M_CAN's message RAM.
            select(poll_fn(|cx| can_rx.poll_ready(cx)), outcomes.read_outcome()),
            select(props.wait_errors(), async {
                match deadline {
                    Some(d) => Timer::at(d).await,
                    None => core::future::pending().await,
                }
            }),
        )
        .await;

        // A transmit outcome follows the errors that led to it (retransmissions, a failed one-shot attempt), but the
        // select takes it first: report those errors before it, as they happened on the bus.
        if matches!(ev, Either4::Third(Either::Second(_))) && props.has_errors() {
            refresh = true;
            if bus.on_errors(name, chan, config, &props, props.take_errors()) {
                can_tx.cancel_all();
                if !in_flight.is_empty() {
                    bus.cancelled = Some(DropReason::BusOff);
                }
            }
        }

        match ev {
            Either4::First((Ctrl::Status, respond)) => {
                if respond {
                    let psr = props.protocol_status();
                    chan.response.signal(Response::Status(st.status(psr)));
                }
            }
            Either4::First((Ctrl::Start, respond)) => {
                if respond {
                    chan.response.signal(Response::Done);
                }
            }
            Either4::First(c) => return c,

            Either4::Second(()) => {
                // Only this task takes frames from its queue.
                let Ok(req) = chan.tx.try_receive() else {
                    continue;
                };
                let marker = next_marker;
                next_marker = next_marker.wrapping_add(1);
                // There is room in the M_CAN's queue (16 elements, at most MAX_IN_FLIGHT used): no wait.
                match can_tx.write_marked(&req.frame, marker).await {
                    Ok(()) => {
                        if in_flight.is_empty() {
                            progress = Instant::now();
                        }
                        in_flight.push_back(InFlight {
                            marker,
                            sent: sent(req.frame),
                            tag: req.tag,
                        });
                    }
                    Err(e) => {
                        warn!("CAN{}: frame refused: {}", name, e);
                        chan.mark_trouble();
                        if let Some(tag) = req.tag {
                            // Not sendable with this configuration: report it rather than leave the host waiting.
                            chan.push_reserved(Event::Dropped {
                                sent: sent(req.frame),
                                tag,
                                reason: DropReason::Failed,
                                ts: Timestamp::now(),
                            })
                            .await;
                        }
                    }
                }
            }

            Either4::Third(Either::First(())) => {
                // Only this task takes frames from its FIFO. The event is built from the frame where it lies, so
                // the payload is copied once on the way to the queue.
                let Some(pushed) = can_rx.try_read_with(|m| {
                    chan.push(Event::Rx {
                        frame: m.to_frame(),
                        ts: Timestamp::now(),
                    })
                }) else {
                    continue;
                };
                st.rx = st.rx.wrapping_add(1);
                chan.mark_activity();
                if !pushed {
                    chan.count_lost();
                    debug!("CAN{}: event queue full, frame lost", name);
                }
            }

            Either4::Third(Either::Second(TxOutcome::Sent(event))) => {
                let Some(pos) = in_flight.position(event.marker) else {
                    warn!("CAN{}: transmit event for no frame in flight ({})", name, event.marker);
                    continue;
                };
                // Older frames without an outcome: with retransmission they were sent and their transmit events were
                // lost (they go out in order); in one-shot mode they may have failed, which is reported separately.
                let first = if config.one_shot { pos } else { 0 };
                let now = Instant::now();
                for p in first..=pos {
                    let Some(f) = in_flight.take(p) else { continue };
                    if p != pos {
                        warn!("CAN{}: transmit event lost; frame counted as sent", name);
                    }
                    st.tx = st.tx.wrapping_add(1);
                    if let Some(tag) = f.tag {
                        let ev = Event::Echo {
                            sent: f.sent,
                            tag,
                            ts: Timestamp::at(now),
                        };
                        // As `push_reserved`, with the wait off the common path.
                        if let Err(TrySendError::Full(ev)) = chan.events.try_send(ev) {
                            chan.events.send(ev).await;
                        }
                    }
                }
                in_flight.trim();
                chan.mark_activity();
                progress = now;
                if in_flight.is_empty() {
                    bus.cancelled = None;
                }
            }

            Either4::Third(Either::Second(TxOutcome::Unsent { marker })) => {
                let Some(f) = in_flight.position(marker).and_then(|pos| in_flight.take(pos)) else {
                    continue;
                };
                in_flight.trim();
                let reason = bus.cancelled.unwrap_or(DropReason::Failed);
                debug!("CAN{}: frame dropped ({})", name, reason);
                chan.mark_trouble();
                if let Some(tag) = f.tag {
                    chan.push_reserved(Event::Dropped {
                        sent: f.sent,
                        tag,
                        reason,
                        ts: Timestamp::now(),
                    })
                    .await;
                }
                progress = Instant::now();
                if in_flight.is_empty() {
                    bus.cancelled = None;
                }
            }

            Either4::Fourth(Either::First(errors)) => {
                refresh = true;
                if bus.on_errors(name, chan, config, &props, errors) {
                    can_tx.cancel_all();
                    if !in_flight.is_empty() {
                        bus.cancelled = Some(DropReason::BusOff);
                    }
                }
            }
            Either4::Fourth(Either::Second(())) => {
                let now = Instant::now();
                if bus.recover_at.is_some_and(|r| r <= now) {
                    info!("CAN{}: bus-off recovery", name);
                    bus.recover_at = None;
                    props.recover();
                } else if ack_deadline.is_some_and(|a| a <= now) {
                    warn!(
                        "CAN{}: no ACK for {} ms, dropping {} frames in flight",
                        name,
                        ACK_TIMEOUT.as_millis(),
                        in_flight.len()
                    );
                    can_tx.cancel_all();
                    bus.cancelled = Some(DropReason::AckTimeout);
                }
            }
        }
    }
}

/// The HAL configuration for `c`, if its timing values fit the HAL's types (the HAL checks the M_CAN's limits).
fn hal_config(c: &Config) -> Option<can::Config> {
    let nominal = bit_timing(&c.nominal)?;
    let mut hal = can::Config::new(CAN_CLOCK_HZ, nominal);
    if let Some(d) = &c.data {
        let timing = bit_timing(d)?;
        // Transmitter delay compensation: only possible with a data prescaler of 1 or 2 (ISO 11898-1), where it's
        // also needed (fast data phases). Offset = the sample point, in CAN clock periods.
        let offset = d.brp as u32 * (1 + d.tseg1 as u32);
        let tdc = (d.brp <= 2 && offset <= 127).then_some(Tdc {
            offset: offset as u8,
            filter_window: 0,
        });
        hal.data_phase = Some(DataPhase {
            timing,
            bit_rate_switching: true,
            tdc,
        });
    }
    hal.mode = match (c.listen_only, c.loopback) {
        (false, false) => OperatingMode::Normal,
        (true, false) => OperatingMode::BusMonitoring,
        (false, true) => OperatingMode::ExternalLoopback,
        (true, true) => OperatingMode::InternalLoopback,
    };
    hal.non_iso = c.non_iso;
    hal.automatic_retransmission = !c.one_shot;
    Some(hal)
}

fn bit_timing(t: &Timing) -> Option<BitTiming> {
    let byte = |v: u16| u8::try_from(v).ok();
    Some(BitTiming::new(t.brp, byte(t.tseg1)?, byte(t.tseg2)?, byte(t.sjw)?))
}

/// The frames in flight, oldest first, in a ring of `MAX_IN_FLIGHT` slots.
///
/// A frame whose outcome is known is taken out of its slot, which stays in the ring as an empty one until it reaches
/// the front ([`trim`](Self::trim)). Nothing ever moves, and the order of the others holds. Outcomes usually come
/// oldest first, so the slot taken is usually the front one; empty slots in the middle come only from one-shot
/// failures and cancellations.
struct InFlightList {
    slots: heapless::Deque<Option<InFlight>, MAX_IN_FLIGHT>,
    /// Frames still waiting for their outcome (the non-empty slots).
    live: usize,
}

impl InFlightList {
    const fn new() -> Self {
        Self {
            slots: heapless::Deque::new(),
            live: 0,
        }
    }

    /// Frames still waiting for their outcome.
    fn len(&self) -> usize {
        self.live
    }

    fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Whether another frame fits. Empty slots behind a pending one still count as used until it's resolved.
    fn has_room(&self) -> bool {
        !self.slots.is_full()
    }

    /// Appends; the caller checks [`has_room`](Self::has_room).
    fn push_back(&mut self, f: InFlight) {
        if self.slots.push_back(Some(f)).is_err() {
            panic!("in-flight list full");
        }
        self.live += 1;
    }

    /// The slot of the frame with `marker`, counted from the oldest.
    fn position(&self, marker: u8) -> Option<usize> {
        self.slots
            .iter()
            .position(|s| s.as_ref().is_some_and(|f| f.marker == marker))
    }

    /// Takes the frame out of slot `pos`; `None` if that slot is empty. Positions stay valid until [`trim`](Self::trim).
    fn take(&mut self, pos: usize) -> Option<InFlight> {
        let f = self.slots.get_mut(pos)?.take();
        if f.is_some() {
            self.live -= 1;
        }
        f
    }

    /// Drops the empty slots at the front.
    fn trim(&mut self) {
        while self.slots.pop_front_if(|s| s.is_none()).is_some() {}
    }
}

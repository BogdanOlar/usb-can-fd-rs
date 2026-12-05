//! Firmware for the Waveshare USB-CAN-FD-B (LPC54616J512BD100), not made or endorsed by
//! Waveshare. The host interface is chosen at build time: the
//! `gs-usb` feature (default; `gs-usb-cangaroo-compat` is `gs-usb` made to work with cangaroo) or `wscanfd`.
//!
//! 180 MHz from the 12 MHz crystal (160 MHz with `gs-usb-cangaroo-compat`), PWR LED on, the serial number from the
//! EEPROM, one task per CAN channel (`can_chan`), and the host interface. See `CLAUDE.md` for the state of things.

#![no_std]
#![no_main]

#[cfg(all(feature = "wscanfd", feature = "gs-usb"))]
compile_error!(
    "pick one host interface: feature `wscanfd` or `gs-usb`, not both (`gs-usb-cangaroo-compat` turns on `gs-usb`)"
);
#[cfg(not(any(feature = "wscanfd", feature = "gs-usb")))]
compile_error!("pick a host interface: feature `gs-usb` (the default) or `wscanfd`");

mod can_chan;
mod dfu;
#[cfg(feature = "gs-usb")]
mod gs_usb;
#[cfg(feature = "prof")]
mod prof;
mod rom_isp;
mod serial_number;
mod version;
#[cfg(feature = "wscanfd")]
mod wscanfd;

use defmt::info;
use embassy_executor::Spawner;
use embassy_time::Instant;
use lpc54616_hal::clocks::{ClkIn, ClockConfig, PllSource};
use lpc54616_hal::gpio::{Level, Output};
use lpc54616_hal::usb::{self, Driver};
use lpc54616_hal::{Peri, bind_interrupts, can, peripherals};
use static_cell::ConstStaticCell;
use {defmt_rtt as _, panic_probe as _};

defmt::timestamp!("{=u64:us}", Instant::now().as_micros());

#[cfg(not(feature = "prof"))]
bind_interrupts!(struct Irqs {
    USB1 => usb::InterruptHandler<peripherals::USB1>;
    CAN0_IRQ0 => can::InterruptHandler<peripherals::CAN0>;
    CAN1_IRQ0 => can::InterruptHandler<peripherals::CAN1>;
});

// With profiling: each handler timed.
#[cfg(feature = "prof")]
bind_interrupts!(struct Irqs {
    USB1 => prof::IsrStart, usb::InterruptHandler<peripherals::USB1>, prof::IsrEnd<0>;
    CAN0_IRQ0 => prof::IsrStart, can::InterruptHandler<peripherals::CAN0>, prof::IsrEnd<1>;
    CAN1_IRQ0 => prof::IsrStart, can::InterruptHandler<peripherals::CAN1>, prof::IsrEnd<2>;
});

/// The main clock: 180 MHz, the chip's maximum, for a 60 MHz CAN clock (180 / 3).
#[cfg(not(feature = "gs-usb-cangaroo-compat"))]
pub const CORE_HZ: u32 = 180_000_000;
/// The main clock: 160 MHz with `gs-usb-cangaroo-compat`, for an 80 MHz CAN clock (160 / 2), at ~11 % less CPU.
#[cfg(feature = "gs-usb-cangaroo-compat")]
pub const CORE_HZ: u32 = 160_000_000;

/// The main clock from the 12 MHz crystal (the USB driver needs the crystal and AHB >= 90 MHz).
const CLOCKS: ClockConfig = ClockConfig::pll(PllSource::ClkIn(ClkIn::Crystal(12_000_000)), CORE_HZ);
const _: () = core::assert!(CLOCKS.validate().is_ok());
// USB1's 48 MHz comes from the USB PLL (12 MHz crystal); `Driver::new` would panic otherwise.
const _: () = core::assert!(matches!(
    usb::check_clocks(&CLOCKS, usb::ClockSelect::Auto),
    Ok(usb::ClockSource::UsbPll)
));

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let mut config = lpc54616_hal::Config::default();
    config.clocks = CLOCKS;
    let p = lpc54616_hal::init(config);
    #[cfg(feature = "wscanfd")]
    info!(
        "usb-can-fd-rs {} ({}): wscanfd interface",
        version::VERSION,
        version::GIT
    );
    #[cfg(feature = "gs-usb")]
    info!(
        "usb-can-fd-rs {} ({}): gs_usb interface",
        version::VERSION,
        version::GIT
    );

    // PWR red: PIO1_12 high with the other LED-matrix lines low (see CLAUDE.md, "LEDs"). Kept for the program's life.
    let pwr = Output::new(p.PIO1_12, Level::High);
    let aux = [
        Output::new(p.PIO1_22, Level::Low),
        Output::new(p.PIO1_24, Level::Low),
        Output::new(p.PIO0_8, Level::Low),
        Output::new(p.PIO0_7, Level::Low),
        Output::new(p.PIO1_5, Level::Low),
        Output::new(p.PIO1_6, Level::Low),
        Output::new(p.PIO1_23, Level::Low),
        Output::new(p.PIO1_26, Level::Low),
        Output::new(p.PIO1_29, Level::Low),
    ];
    core::mem::forget((pwr, aux));

    #[cfg(feature = "prof")]
    prof::start(spawner);

    let serial = serial_number::read(p.EEPROM);
    info!("serial number: {=[u8]:a}", serial);

    spawner.spawn(can1_task(p.CAN0, p.PIO1_2, p.PIO1_3).unwrap());
    spawner.spawn(can2_task(p.CAN1, p.PIO0_1, p.PIO0_0).unwrap());

    let driver = Driver::new(p.USB1, p.USBHSH, Irqs, usb::Config::default());
    #[cfg(feature = "wscanfd")]
    wscanfd::start(spawner, driver, serial);
    #[cfg(feature = "gs-usb")]
    gs_usb::start(spawner, driver, serial);
}

/// The case's CAN1: M_CAN0, TX PIO1_2, RX PIO1_3.
#[embassy_executor::task]
async fn can1_task(
    instance: Peri<'static, peripherals::CAN0>,
    tx: Peri<'static, peripherals::PIO1_2>,
    rx: Peri<'static, peripherals::PIO1_3>,
) -> ! {
    static RAM: ConstStaticCell<can_chan::AlignedRam> = ConstStaticCell::new(can_chan::AlignedRam::new());
    can_chan::run(0, instance, tx, rx, Irqs, RAM.take()).await
}

/// The case's CAN2: M_CAN1, TX PIO0_1, RX PIO0_0.
#[embassy_executor::task]
async fn can2_task(
    instance: Peri<'static, peripherals::CAN1>,
    tx: Peri<'static, peripherals::PIO0_1>,
    rx: Peri<'static, peripherals::PIO0_0>,
) -> ! {
    static RAM: ConstStaticCell<can_chan::AlignedRam> = ConstStaticCell::new(can_chan::AlignedRam::new());
    can_chan::run(1, instance, tx, rx, Irqs, RAM.take()).await
}

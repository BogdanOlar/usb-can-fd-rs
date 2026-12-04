//! Firmware for the Waveshare USB-CAN-FD-B (LPC54616J512BD100). The host interface is chosen at build time: the
//! `wscanfd` feature (default) or `gs-usb`.
//!
//! Milestone 1: 180 MHz from the 12 MHz crystal, PWR LED on, the serial number from the EEPROM, and the USB device
//! `wscanfd` binds to, answering the open handshake, device info and close. CAN comes next: see `CLAUDE.md`.

#![no_std]
#![no_main]

#[cfg(all(feature = "wscanfd", feature = "gs-usb"))]
compile_error!("pick one host interface: feature `wscanfd` or `gs-usb`, not both");
#[cfg(not(any(feature = "wscanfd", feature = "gs-usb")))]
compile_error!("pick a host interface: feature `wscanfd` (the default) or `gs-usb`");
#[cfg(feature = "gs-usb")]
compile_error!("the gs_usb interface isn't written yet");

mod serial_number;
#[cfg(feature = "wscanfd")]
mod wscanfd;

use defmt::info;
use embassy_executor::Spawner;
use embassy_time::Instant;
use lpc54616_hal::clocks::{ClkIn, ClockConfig, PllSource};
use lpc54616_hal::gpio::{Level, Output};
use lpc54616_hal::usb::{self, Driver};
use lpc54616_hal::{bind_interrupts, peripherals};
use {defmt_rtt as _, panic_probe as _};

defmt::timestamp!("{=u64:us}", Instant::now().as_micros());

bind_interrupts!(struct Irqs {
    USB1 => usb::InterruptHandler<peripherals::USB1>;
});

/// 180 MHz from the 12 MHz crystal (the USB driver needs the crystal and AHB >= 90 MHz; CAN wants 180 / 3 = 60 MHz).
const CLOCKS: ClockConfig = ClockConfig::pll(PllSource::ClkIn(ClkIn::Crystal(12_000_000)), 180_000_000);
const _: () = core::assert!(CLOCKS.validate().is_ok());

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let mut config = lpc54616_hal::Config::default();
    config.clocks = CLOCKS;
    let p = lpc54616_hal::init(config);
    info!("waveshare-usb-can-fd-rs: milestone 1");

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

    let serial = serial_number::read(p.EEPROM);
    info!("serial number: {=[u8]:a}", serial);

    let driver = Driver::new(p.USB1, p.USBHSH, Irqs, usb::Config::default());
    #[cfg(feature = "wscanfd")]
    wscanfd::start(spawner, driver, serial);
}

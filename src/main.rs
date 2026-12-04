//! Firmware for the Waveshare USB-CAN-FD-B (LPC54616J512BD100). The host interface is chosen at build time: the
//! `wscanfd` feature (default) or `gs-usb`.
//!
//! Milestone 0 (scaffold): 180 MHz from the 12 MHz crystal, PWR LED on, and the USB device `wscanfd` binds to
//! (04d8:0053, interface 0 with bulk endpoints 0x01, 0x81, 0x82, 0x83 of 512 bytes). Nothing behind the endpoints
//! yet: OUT transfers on 0x01 are logged and dropped, the IN endpoints are never armed (the host gets NAKs). The
//! protocol, CAN and the serial number come next: see `CLAUDE.md`.

#![no_std]
#![no_main]

#[cfg(all(feature = "wscanfd", feature = "gs-usb"))]
compile_error!("pick one host interface: feature `wscanfd` or `gs-usb`, not both");
#[cfg(not(any(feature = "wscanfd", feature = "gs-usb")))]
compile_error!("pick a host interface: feature `wscanfd` (the default) or `gs-usb`");
#[cfg(feature = "gs-usb")]
compile_error!("the gs_usb interface isn't written yet");

use defmt::info;
use embassy_executor::Spawner;
use embassy_time::Instant;
use embassy_usb::driver::{Direction, Endpoint as _, EndpointAddress, EndpointOut as _};
use embassy_usb::{Builder, UsbDevice};
use lpc54616_hal::clocks::{ClkIn, ClockConfig, PllSource};
use lpc54616_hal::gpio::{Level, Output};
use lpc54616_hal::usb::{self, Driver};
use lpc54616_hal::{bind_interrupts, peripherals};
use static_cell::ConstStaticCell;
use {defmt_rtt as _, panic_probe as _};

defmt::timestamp!("{=u64:us}", Instant::now().as_micros());

bind_interrupts!(struct Irqs {
    USB1 => usb::InterruptHandler<peripherals::USB1>;
});

/// 180 MHz from the 12 MHz crystal (the USB driver needs the crystal and AHB >= 90 MHz; CAN wants 180 / 3 = 60 MHz).
const CLOCKS: ClockConfig = ClockConfig::pll(PllSource::ClkIn(ClkIn::Crystal(12_000_000)), 180_000_000);
const _: () = core::assert!(CLOCKS.validate().is_ok());

/// Bulk max packet size on every endpoint (high speed).
const MPS: u16 = 512;

type UsbDriver = Driver<'static, peripherals::USB1>;
type EpOut = <UsbDriver as embassy_usb::driver::Driver<'static>>::EndpointOut;

#[embassy_executor::main]
async fn main(spawner: Spawner) -> ! {
    let mut config = lpc54616_hal::Config::default();
    config.clocks = CLOCKS;
    let p = lpc54616_hal::init(config);
    info!("waveshare-usb-can-fd-rs: milestone 0 (USB descriptors only)");

    // PWR red: PIO1_12 high with the other LED-matrix lines low (see CLAUDE.md, "LEDs"). Kept for the program's life.
    let _pwr = Output::new(p.PIO1_12, Level::High);
    let _aux = [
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

    let driver = Driver::new(p.USB1, p.USBHSH, Irqs, usb::Config::default());

    // `wscanfd` matches VID:PID 04d8:0053, interface 0. The rest copies the original device (CLAUDE.md, "The USB
    // device").
    let mut config = embassy_usb::Config::new(0x04d8, 0x0053);
    config.device_class = 0;
    config.device_sub_class = 0;
    config.device_protocol = 0;
    config.composite_with_iads = false;
    config.device_release = 0x0100;
    config.manufacturer = Some("NXP SEMICONDUCTORS");
    config.product = Some("USB CANFD DEBUG");
    // No serial string: the protocol's device info carries the serial number.
    config.serial_number = None;
    config.max_power = 500;
    config.self_powered = false;
    config.max_packet_size_0 = 64;

    static CONFIG_DESC: ConstStaticCell<[u8; 256]> = ConstStaticCell::new([0; 256]);
    static BOS_DESC: ConstStaticCell<[u8; 64]> = ConstStaticCell::new([0; 64]);
    static CONTROL_BUF: ConstStaticCell<[u8; 64]> = ConstStaticCell::new([0; 64]);
    let mut builder = Builder::new(
        driver,
        config,
        CONFIG_DESC.take(),
        BOS_DESC.take(),
        &mut [],
        CONTROL_BUF.take(),
    );

    // One vendor interface with the endpoints `wscanfd` checks for.
    let mut function = builder.function(0xFF, 0, 0);
    let mut interface = function.interface();
    let mut alt = interface.alt_setting(0xFF, 0, 0, None);
    let _reply_in = alt.endpoint_bulk_in(Some(EndpointAddress::from_parts(1, Direction::In)), MPS);
    let cmd_out = alt.endpoint_bulk_out(Some(EndpointAddress::from_parts(1, Direction::Out)), MPS);
    let _can1_in = alt.endpoint_bulk_in(Some(EndpointAddress::from_parts(2, Direction::In)), MPS);
    let _can2_in = alt.endpoint_bulk_in(Some(EndpointAddress::from_parts(3, Direction::In)), MPS);
    drop(function);
    let device = builder.build();

    spawner.spawn(usb_task(device).unwrap());
    log_out(cmd_out).await
}

#[embassy_executor::task]
async fn usb_task(mut device: UsbDevice<'static, UsbDriver>) -> ! {
    device.run().await
}

/// Logs and drops OUT transfers (placeholder for the command parser).
async fn log_out(mut ep: EpOut) -> ! {
    let mut buf = [0u8; 4096];
    loop {
        ep.wait_enabled().await;
        while let Ok(n) = ep.read_transfer(&mut buf).await {
            info!("OUT 0x{:02x}: {} bytes {=[u8]:02x}", ep.info().addr.index(), n, &buf[..n.min(16)]);
        }
    }
}

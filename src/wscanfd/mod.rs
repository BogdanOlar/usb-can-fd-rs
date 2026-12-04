//! The `wscanfd` host interface: the USB device the Linux `wscanfd` driver binds to, and its commands.
//!
//! Endpoints (all bulk, 512 bytes): 0x01 OUT commands, 0x81 IN replies, 0x82/0x83 IN received frames and echoes for
//! CAN1/CAN2. 0x81 is armed only when a reply is ready; 0x82/0x83 aren't armed at all yet (milestone 2), so the host
//! gets NAKs there.

pub mod proto;

use defmt::{debug, info, warn};
use embassy_executor::Spawner;
use embassy_usb::driver::{Direction, Endpoint as _, EndpointAddress, EndpointIn as _, EndpointOut as _};
use embassy_usb::{Builder, UsbDevice};
use lpc54616_hal::{peripherals, usb};
use static_cell::ConstStaticCell;

use crate::serial_number;

/// Bulk max packet size on every endpoint (high speed).
const MPS: u16 = 512;

/// Hardware version reported in the device info reply: the board is V2.00.
const HW_VERSION: u16 = 0x0200;
/// Firmware version reported in the device info reply. `wscanfd` turns on echo mode from 0x0213; 3.xx tells this
/// firmware apart from the original 2.xx.
const FW_VERSION: u16 = 0x0300;
/// CAN channels.
const CHANNELS: u8 = 2;

type UsbDriver = usb::Driver<'static, peripherals::USB1>;
type EpOut = <UsbDriver as embassy_usb::driver::Driver<'static>>::EndpointOut;
type EpIn = <UsbDriver as embassy_usb::driver::Driver<'static>>::EndpointIn;

/// Builds the USB device and starts its tasks.
pub fn start(spawner: Spawner, driver: UsbDriver, serial: [u8; serial_number::LEN]) {
    // `wscanfd` matches VID:PID 04d8:0053, interface 0, and checks for the bulk endpoints 0x01, 0x81, 0x82, 0x83.
    // The rest keeps the original device's details (CLAUDE.md, "The USB device").
    let mut config = embassy_usb::Config::new(0x04d8, 0x0053);
    config.device_class = 0;
    config.device_sub_class = 0;
    config.device_protocol = 0;
    config.composite_with_iads = false;
    config.device_release = 0x0100;
    config.manufacturer = Some("NXP SEMICONDUCTORS");
    config.product = Some("USB CANFD DEBUG");
    // No serial string: the device info reply carries the serial number.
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

    let mut function = builder.function(0xFF, 0, 0);
    let mut interface = function.interface();
    let mut alt = interface.alt_setting(0xFF, 0, 0, None);
    let reply_in = alt.endpoint_bulk_in(Some(EndpointAddress::from_parts(1, Direction::In)), MPS);
    let cmd_out = alt.endpoint_bulk_out(Some(EndpointAddress::from_parts(1, Direction::Out)), MPS);
    let _can1_in = alt.endpoint_bulk_in(Some(EndpointAddress::from_parts(2, Direction::In)), MPS);
    let _can2_in = alt.endpoint_bulk_in(Some(EndpointAddress::from_parts(3, Direction::In)), MPS);
    drop(function);
    let device = builder.build();

    let info = proto::DeviceInfo {
        hw_version: HW_VERSION,
        fw_version: FW_VERSION,
        channels: CHANNELS,
        serial,
    };
    spawner.spawn(usb_task(device).unwrap());
    spawner.spawn(command_task(cmd_out, reply_in, info).unwrap());
}

#[embassy_executor::task]
async fn usb_task(mut device: UsbDevice<'static, UsbDriver>) -> ! {
    device.run().await
}

/// Reads command transfers on 0x01, handles each packet in them, and sends the replies on 0x81.
#[embassy_executor::task]
async fn command_task(mut out: EpOut, mut reply: EpIn, info: proto::DeviceInfo) -> ! {
    // One transfer can hold several packets; 4 KB is room for at least eight of the largest.
    static RX: ConstStaticCell<[u8; 4096]> = ConstStaticCell::new([0; 4096]);
    static TX: ConstStaticCell<[u8; proto::MAX_PACKET]> = ConstStaticCell::new([0; proto::MAX_PACKET]);
    let (rx, tx) = (RX.take(), TX.take());

    loop {
        out.wait_enabled().await;
        info!("wscanfd: configured");
        loop {
            let n = match out.read_transfer(rx).await {
                Ok(n) => n,
                Err(e) => {
                    info!("wscanfd: 0x01 {}", e);
                    break;
                }
            };
            let mut at = 0;
            while at < n {
                let (pkt, used) = match proto::parse(&rx[at..n]) {
                    Ok(p) => p,
                    Err(e) => {
                        warn!("wscanfd: bad packet at {}/{}: {}", at, n, e);
                        break;
                    }
                };
                at += used;
                if let Some(len) = handle(&pkt, &info, &mut tx[proto::HEADER_LEN..]) {
                    let total = proto::frame_in_place(tx, pkt.cmd, len);
                    // Replies are shorter than 512 bytes: never a zero-length packet.
                    if let Err(e) = reply.write_transfer(&tx[..total], false).await {
                        info!("wscanfd: 0x81 {}", e);
                    }
                    let s = usb::usb15_stats::<peripherals::USB1>();
                    debug!(
                        "USB.15: holds {}, skips {}, too late {}",
                        s.holds, s.skips, s.skips_too_late
                    );
                }
            }
        }
    }
}

/// Handles one command. Writes the reply's payload to `out` and returns its length, or `None` for no reply.
fn handle(pkt: &proto::Packet<'_>, info: &proto::DeviceInfo, out: &mut [u8]) -> Option<usize> {
    match pkt.cmd {
        proto::cmd::OPEN => {
            info!("wscanfd: open");
            let out: &mut [u8; proto::OPEN_LEN] = (&mut out[..proto::OPEN_LEN]).try_into().unwrap();
            proto::open_reply(pkt.payload, out);
            Some(proto::OPEN_LEN)
        }
        proto::cmd::DEVICE_INFO => {
            info!("wscanfd: device info");
            let out: &mut [u8; proto::DEVICE_INFO_LEN] = (&mut out[..proto::DEVICE_INFO_LEN]).try_into().unwrap();
            proto::device_info_reply(info, out);
            Some(proto::DEVICE_INFO_LEN)
        }
        proto::cmd::CLOSE => {
            info!("wscanfd: close");
            out[..2].copy_from_slice(&proto::CLOSE_REPLY);
            Some(2)
        }
        other => {
            warn!(
                "wscanfd: command {=u16:#06x} not handled ({} bytes), no reply",
                other,
                pkt.payload.len()
            );
            None
        }
    }
}

//! The `wscanfd` host interface: the USB device the Linux `wscanfd` driver binds to, and its commands.
//!
//! Endpoints (all bulk, 512 bytes): 0x01 OUT commands and frames to send, 0x81 IN replies, 0x82/0x83 IN received
//! frames and echoes for CAN1/CAN2. An IN endpoint is armed only when it has something to send: replies on 0x81,
//! records on 0x82/0x83 (as many whole records as fit in 511 bytes). Otherwise the host gets NAKs.
//!
//! While a channel's queue of frames to send is full, 0x01 isn't read: the host waits (NAKs), nothing is dropped.

pub mod proto;

use defmt::{debug, info, warn};
use embassy_executor::Spawner;
use embassy_usb::driver::{Direction, Endpoint as _, EndpointAddress, EndpointIn as _, EndpointOut as _};
use embassy_usb::{Builder, UsbDevice};
use lpc54616_hal::{peripherals, usb};
use static_cell::ConstStaticCell;

use crate::can_chan::{self, CHANNELS, Ctrl, Event, Response, TxRequest};
use crate::serial_number;

/// Bulk max packet size on every endpoint (high speed).
const MPS: u16 = 512;

/// Hardware version reported in the device info reply: the board is V2.00.
const HW_VERSION: u16 = 0x0200;
/// Firmware version reported in the device info reply. `wscanfd` turns on echo mode from 0x0213; 3.xx tells this
/// firmware apart from the original 2.xx.
const FW_VERSION: u16 = 0x0300;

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
    // Holds the DFU interface's name (~80 bytes).
    static CONTROL_BUF: ConstStaticCell<[u8; 128]> = ConstStaticCell::new([0; 128]);
    const _: () = core::assert!(128 >= crate::dfu::CONTROL_BUF_MIN);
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
    let can1_in = alt.endpoint_bulk_in(Some(EndpointAddress::from_parts(2, Direction::In)), MPS);
    let can2_in = alt.endpoint_bulk_in(Some(EndpointAddress::from_parts(3, Direction::In)), MPS);
    drop(function);

    // The SYS LED follows the device's state.
    crate::leds::add_usb_handler(&mut builder);

    // Interface 1: firmware updates through the boot ROM's DFU mode (not part of the `wscanfd` protocol; its driver
    // binds interface 0 only). No MS OS descriptors: this device has none.
    crate::dfu::add(spawner, &mut builder, false);
    let device = builder.build();

    let info = proto::DeviceInfo {
        hw_version: HW_VERSION,
        fw_version: FW_VERSION,
        channels: CHANNELS.len() as u8,
        serial,
    };
    spawner.spawn(usb_task(device).unwrap());
    spawner.spawn(command_task(cmd_out, reply_in, info).unwrap());
    spawner.spawn(records_task(can1_in, 0).unwrap());
    spawner.spawn(records_task(can2_in, 1).unwrap());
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
                if let Some(len) = handle(&pkt, &info, &mut tx[proto::HEADER_LEN..]).await {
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
async fn handle(pkt: &proto::Packet<'_>, info: &proto::DeviceInfo, out: &mut [u8]) -> Option<usize> {
    let p = pkt.payload;
    let reply = |out: &mut [u8], r: &[u8]| {
        out[..r.len()].copy_from_slice(r);
        Some(r.len())
    };
    match pkt.cmd {
        proto::cmd::TRANSMIT => {
            transmit(p).await;
            None
        }
        proto::cmd::OPEN => {
            info!("wscanfd: open");
            let out: &mut [u8; proto::OPEN_LEN] = (&mut out[..proto::OPEN_LEN]).try_into().unwrap();
            proto::open_reply(p, out);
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
            for chan in &CHANNELS {
                chan.control(Ctrl::Close).await;
            }
            reply(out, &proto::CLOSE_REPLY)
        }
        proto::cmd::INIT_CAN => {
            match proto::parse_init(p) {
                Some(i) if (i.channel as usize) < CHANNELS.len() => {
                    if let Some(m) = i.unknown_mode {
                        warn!(
                            "wscanfd: CAN{}: mode {} not supported, normal mode instead",
                            i.channel + 1,
                            m
                        );
                    }
                    let config = can_chan::Config {
                        nominal: timing(i.nominal),
                        data: i.fd.then(|| timing(i.data)),
                        listen_only: i.listen_only,
                        loopback: false,
                        non_iso: i.non_iso,
                        one_shot: false,
                        bus_errors: false,
                    };
                    CHANNELS[i.channel as usize].control(Ctrl::Init(config)).await;
                }
                _ => warn!("wscanfd: bad InitCAN {=[u8]:02x}", p),
            }
            reply(out, &proto::EMPTY_REPLY)
        }
        proto::cmd::START_CAN => {
            if let Some(chan) = channel(proto::start_channel(p), "StartCAN") {
                chan.control(Ctrl::Start).await;
            }
            reply(out, &proto::EMPTY_REPLY)
        }
        proto::cmd::RESET_CAN => {
            if let Some(chan) = channel(proto::channel_at_4(p), "ResetCAN") {
                chan.control(Ctrl::Reset).await;
            }
            reply(out, &proto::OK_REPLY)
        }
        proto::cmd::CLEAR_BUFFER => {
            if let Some(chan) = channel(proto::channel_at_4(p), "ClearBuffer") {
                chan.control(Ctrl::Clear).await;
            }
            reply(out, &proto::OK_REPLY)
        }
        proto::cmd::FILTER => {
            if proto::filter_accept_all(p).is_none() {
                warn!("wscanfd: only accept-all filters are supported; still accepting all");
            }
            reply(out, &proto::FILTER_REPLY)
        }
        proto::cmd::GET_STATUS => {
            let ch = proto::channel_at_4(p).unwrap_or(0);
            let (rx, tx, psr) = match channel(Some(ch), "GetStatus") {
                Some(chan) => match chan.control(Ctrl::Status).await {
                    Response::Status(s) if s.config.is_some() => (s.rx, s.tx, s.psr),
                    _ => (0, 0, 0),
                },
                None => (0, 0, 0),
            };
            let out: &mut [u8; proto::STATUS_LEN] = (&mut out[..proto::STATUS_LEN]).try_into().unwrap();
            proto::status_reply(ch, rx, tx, psr, out);
            Some(proto::STATUS_LEN)
        }
        proto::cmd::GET_PARA => {
            let mut channels = [None, None];
            for (slot, chan) in channels.iter_mut().zip(&CHANNELS) {
                if let Response::Status(s) = chan.control(Ctrl::Status).await {
                    *slot = s.config.map(|c| proto::ParaChannel {
                        listen_only: c.listen_only,
                        nominal: proto_timing(c.nominal),
                        data: c.data.map(proto_timing),
                    });
                }
            }
            let out: &mut [u8; proto::PARA_LEN] = (&mut out[..proto::PARA_LEN]).try_into().unwrap();
            proto::para_reply(&channels, out);
            Some(proto::PARA_LEN)
        }
        other => {
            warn!(
                "wscanfd: command {=u16:#06x} not handled ({} bytes), no reply",
                other,
                p.len()
            );
            None
        }
    }
}

/// Queues a frame to send. Waits while the channel's queue is full (the caller then doesn't read 0x01).
async fn transmit(p: &[u8]) {
    let Some(t) = proto::parse_transmit(p) else {
        warn!("wscanfd: bad Transmit ({} bytes)", p.len());
        return;
    };
    let Some(chan) = CHANNELS.get(t.channel as usize) else {
        warn!("wscanfd: Transmit to channel {}", t.channel);
        return;
    };
    match can_chan::make_frame(t.id, t.extended, t.rtr, t.fd, t.brs, t.len, &t.data) {
        Some(frame) => {
            // Echoes only: the protocol has no way to report a dropped frame.
            let tag = t.echo.then_some(0);
            chan.tx.send(TxRequest { frame, tag }).await
        }
        None => warn!("wscanfd: Transmit with a bad frame (id {=u32:#x})", t.id),
    }
}

/// The channel a command names, or `None` (logged) if there's no such channel.
fn channel(ch: Option<u8>, what: &str) -> Option<&'static can_chan::Chan> {
    let chan = ch.and_then(|c| CHANNELS.get(c as usize));
    if chan.is_none() {
        warn!("wscanfd: {=str} for channel {}", what, ch);
    }
    chan
}

fn timing(t: proto::Timing) -> can_chan::Timing {
    can_chan::Timing {
        brp: t.brp,
        sjw: t.sjw,
        tseg1: t.tseg1,
        tseg2: t.tseg2,
    }
}

fn proto_timing(t: can_chan::Timing) -> proto::Timing {
    proto::Timing {
        brp: t.brp,
        sjw: t.sjw,
        tseg1: t.tseg1,
        tseg2: t.tseg2,
    }
}

/// Sends channel `idx`'s received frames and echoes on its IN endpoint, as many whole records per transfer as fit
/// in 511 bytes. The protocol has no records for the other events: they're skipped.
#[embassy_executor::task(pool_size = 2)]
async fn records_task(mut ep: EpIn, idx: usize) -> ! {
    let chan = &CHANNELS[idx];
    let mut buf = [0u8; proto::MAX_RECORDS_LEN];
    // An event taken from the queue whose record didn't fit in the last transfer.
    let mut pending: Option<Event> = None;
    loop {
        ep.wait_enabled().await;
        loop {
            let mut n = match pending.take() {
                Some(e) => write_record(&e, &mut buf).unwrap_or(0),
                None => 0,
            };
            while n == 0 {
                n = write_record(&chan.events.receive().await, &mut buf).unwrap_or(0);
            }
            while let Ok(e) = chan.events.try_receive() {
                let Some((frame, ..)) = record_parts(&e) else { continue };
                if n + proto::record_len(frame.is_fd()) > buf.len() {
                    pending = Some(e);
                    break;
                }
                n += write_record(&e, &mut buf[n..]).unwrap_or(0);
            }
            // At most 511 bytes: never a multiple of 512, so never a zero-length packet.
            if let Err(e) = ep.write_transfer(&buf[..n], false).await {
                info!("wscanfd: 0x{:02x} {}", 0x82 + idx, e);
                break;
            }
        }
    }
}

/// What an event's record holds (frame, echo, time), if the protocol has a record for it.
fn record_parts(e: &Event) -> Option<(&lpc54616_hal::can::Frame, bool, crate::can_chan::Timestamp)> {
    match e {
        Event::Rx { frame, ts } => Some((frame, false, *ts)),
        Event::Echo { sent: frame, ts, .. } => Some((frame, true, *ts)),
        Event::Dropped { .. } | Event::State { .. } | Event::BusError { .. } => None,
    }
}

/// Writes an event's record to the start of `out`; returns its length, or `None` if the event has no record.
fn write_record(e: &Event, out: &mut [u8]) -> Option<usize> {
    use lpc54616_hal::can::Id;
    let (frame, echo, ts) = record_parts(e)?;
    // 100 us ticks (`Timestamp`'s unit in this build).
    let ts = ts.0;
    let (id, extended) = match frame.id() {
        Id::Standard(s) => (s.as_raw() as u32, false),
        Id::Extended(x) => (x.as_raw(), true),
    };
    let f = proto::RecordFrame {
        id,
        extended,
        rtr: frame.is_remote_frame(),
        fd: frame.is_fd(),
        brs: frame.bit_rate_switching(),
        esi: frame.error_state_indicator(),
        dlc: frame.dlc(),
        data: frame.data(),
    };
    Some(proto::write_record(&f, echo, ts, out))
}

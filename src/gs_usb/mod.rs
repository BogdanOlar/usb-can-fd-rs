//! The `gs_usb` host interface: the USB device Linux's mainline `gs_usb` driver binds to (1d50:606f).
//!
//! One vendor interface with two bulk endpoints, shared by both channels (every frame carries its channel): 0x02 OUT,
//! frames to send; 0x81 IN, received frames, echoes and error frames, one per transfer. Configuration goes through
//! vendor control requests ([`proto::Request`]), answered at once: what a channel must do is posted to its task
//! ([`can_chan::Chan::post`]), and `GET_STATE` reads the snapshot the task keeps.
//!
//! While a channel's queue of frames to send is full, 0x02 isn't read: the host waits (NAKs), nothing is dropped.
//!
//! The device also carries an MS OS 2.0 descriptor set, so Windows binds WinUSB to it without a driver installed.

pub mod proto;

use core::cell::RefCell;
use core::future::poll_fn;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::Poll;

use defmt::{debug, info, warn};
use embassy_executor::Spawner;
use embassy_sync::blocking_mutex::Mutex as BlockingMutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_usb::control::{InResponse, OutResponse, Recipient, Request, RequestType};
use embassy_usb::driver::{Direction, Endpoint as _, EndpointAddress, EndpointIn as _, EndpointOut as _};
use embassy_usb::{Builder, Handler, UsbDevice, msos};
use lpc54616_hal::can::{self, BitTimingLimits, BusState, Id};
use lpc54616_hal::{peripherals, usb};
use static_cell::{ConstStaticCell, StaticCell};

use crate::can_chan::{self, CHANNELS, Ctrl, DropReason, Event, Timestamp, TxRequest};
use crate::{leds, serial_number};

/// Bulk max packet size (high speed).
const MPS: u16 = 512;

/// `DEVICE_CONFIG`'s software version. The driver keeps the identify feature only above 1.
const SW_VERSION: u32 = 2;
/// `DEVICE_CONFIG`'s hardware version.
const HW_VERSION: u32 = 1;

/// The vendor request that reads the MS OS 2.0 descriptor set (to the device, so it can't be taken for a `gs_usb`
/// request, which goes to the interface).
const MSOS_VENDOR_CODE: u8 = 0x20;
/// candleLight's device interface GUID: `candle_api` (cangaroo on Windows) looks for devices by it.
const DEVICE_INTERFACE_GUID: &str = "{c15b4308-04d3-11e6-b3ea-6057189e6443}";

/// The features reported in `BT_CONST`. Not reported: triple sampling (the M_CAN has none), user ID, termination
/// (switches on the board), packet padding.
const FEATURES: u32 = proto::feature::LISTEN_ONLY
    | proto::feature::LOOP_BACK
    | proto::feature::ONE_SHOT
    | proto::feature::HW_TIMESTAMP
    | proto::feature::IDENTIFY
    | proto::feature::FD
    | proto::feature::REQ_USB_QUIRK_LPC546XX
    | proto::feature::BT_CONST_EXT
    | proto::feature::BERR_REPORTING
    | GET_STATE;

/// `GET_STATE`, left out with `gs-usb-cangaroo-compat`: cangaroo (0.7.2) polls it from its GUI thread and crashes
/// when a poll meets the device being closed (stopping a trace). Without it, Linux shows no TEC/REC in
/// `ip -details -statistics`; state changes still come as error frames.
const GET_STATE: u32 = if cfg!(feature = "gs-usb-cangaroo-compat") {
    0
} else {
    proto::feature::GET_STATE
};

/// The `MODE` flags this firmware takes: the features above that are modes.
const MODE_FLAGS: u32 = proto::mode_flag::LISTEN_ONLY
    | proto::mode_flag::LOOP_BACK
    | proto::mode_flag::ONE_SHOT
    | proto::mode_flag::HW_TIMESTAMP
    | proto::mode_flag::FD
    | proto::mode_flag::BERR_REPORTING;

type UsbDriver = usb::Driver<'static, peripherals::USB1>;
type EpOut = <UsbDriver as embassy_usb::driver::Driver<'static>>::EndpointOut;
type EpIn = <UsbDriver as embassy_usb::driver::Driver<'static>>::EndpointIn;

/// Per channel: whether frames to the host carry a timestamp (`MODE` start with hardware timestamps).
static TIMESTAMPS: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
/// Per channel: started anew since the IN task last looked, so the bus state it last reported is void.
static STARTED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

/// Frames per channel kept for their echoes: the driver has at most 10 in flight per channel; more only from host
/// software that doesn't wait for echoes (their echoes then come without the frame).
const ECHO_SLOTS: usize = 16;
type EchoStore = BlockingMutex<CriticalSectionRawMutex, RefCell<proto::EchoStore<ECHO_SLOTS>>>;
/// Per channel: the frames sent and not echoed yet, as the host sent them, for their echoes. Kept here, not in the
/// channel's queues: a frame in every event costs ~8 % of the throughput where the CPU is the limit.
static ECHOES: [EchoStore; 2] = [
    BlockingMutex::new(RefCell::new(proto::EchoStore::new())),
    BlockingMutex::new(RefCell::new(proto::EchoStore::new())),
];

/// Builds the USB device and starts its tasks.
pub fn start(spawner: Spawner, driver: UsbDriver, serial: [u8; serial_number::LEN]) {
    let mut config = embassy_usb::Config::new(0x1d50, 0x606f);
    config.device_class = 0;
    config.device_sub_class = 0;
    config.device_protocol = 0;
    config.composite_with_iads = false;
    // The firmware's version (`lsusb`, `dfu-util -l`). Windows keys its cached driver setup on it: a new version is
    // set up afresh.
    config.device_release = crate::version::BCD_DEVICE;
    // Our own strings: the driver treats "LinkLayer Labs" / "CANtact Pro" as another device.
    config.manufacturer = Some("usb-can-fd-rs");
    config.product = Some("usb-can-fd-rs gs_usb");
    config.serial_number = serial_string(serial);
    config.max_power = 500;
    config.self_powered = false;
    config.max_packet_size_0 = 64;

    static CONFIG_DESC: ConstStaticCell<[u8; 256]> = ConstStaticCell::new([0; 256]);
    static BOS_DESC: ConstStaticCell<[u8; 64]> = ConstStaticCell::new([0; 64]);
    // The MS OS 2.0 set: ~340 bytes for two functions.
    static MSOS_DESC: ConstStaticCell<[u8; 512]> = ConstStaticCell::new([0; 512]);
    // Holds the longest control reply (`BT_CONST_EXT`, 72 bytes) and the DFU interface's name (~80 bytes).
    static CONTROL_BUF: ConstStaticCell<[u8; 256]> = ConstStaticCell::new([0; 256]);
    const _: () = core::assert!(256 >= crate::dfu::CONTROL_BUF_MIN);
    static HANDLER: StaticCell<Control> = StaticCell::new();
    let mut builder = Builder::new(
        driver,
        config,
        CONFIG_DESC.take(),
        BOS_DESC.take(),
        MSOS_DESC.take(),
        CONTROL_BUF.take(),
    );

    // So Windows (8.1 and later) binds WinUSB by itself to each interface (the device is composite: `gs_usb`, then
    // DFU). Interface 0 gets candleLight's device interface GUID: host software finds it by that (candle_api) or
    // through libusb (python-can).
    builder.msos_descriptor(msos::windows_version::WIN8_1, MSOS_VENDOR_CODE);

    // Interface 0: Linux's `gs_usb` binds to interface 0 only.
    let mut function = builder.function(0xFF, 0, 0);
    function.msos_feature(msos::CompatibleIdFeatureDescriptor::new("WINUSB", ""));
    function.msos_feature(msos::RegistryPropertyFeatureDescriptor::new(
        "DeviceInterfaceGUIDs",
        msos::PropertyData::RegMultiSz(&[DEVICE_INTERFACE_GUID]),
    ));
    let mut interface = function.interface();
    let mut alt = interface.alt_setting(0xFF, 0, 0, None);
    // 0x81 and 0x02, as candleLight: Linux's `gs_usb` used exactly these up to 6.12 (later it takes the first bulk
    // IN and OUT endpoint), and so does python-can's `gs_usb` package.
    let ep_in = alt.endpoint_bulk_in(Some(EndpointAddress::from_parts(1, Direction::In)), MPS);
    let ep_out = alt.endpoint_bulk_out(Some(EndpointAddress::from_parts(2, Direction::Out)), MPS);
    drop(function);
    builder.handler(HANDLER.init(Control::new()));

    // The SYS LED follows the device's state.
    crate::leds::add_usb_handler(&mut builder);

    // Interface 1: firmware updates through the boot ROM's DFU mode.
    crate::dfu::add(spawner, &mut builder, true);
    let device = builder.build();

    spawner.spawn(usb_task(device).unwrap());
    spawner.spawn(out_task(ep_out).unwrap());
    spawner.spawn(in_task(ep_in).unwrap());
}

/// The serial number as a string descriptor (printable ASCII up to the first byte that wasn't), if there is one.
fn serial_string(serial: [u8; serial_number::LEN]) -> Option<&'static str> {
    static SERIAL: StaticCell<[u8; serial_number::LEN]> = StaticCell::new();
    let serial = SERIAL.init(serial);
    let len = serial.iter().position(|&b| b == 0).unwrap_or(serial.len());
    core::str::from_utf8(&serial[..len]).ok().filter(|s| !s.is_empty())
}

#[embassy_executor::task]
async fn usb_task(mut device: UsbDevice<'static, UsbDriver>) -> ! {
    device.run().await
}

// ==== Control requests ===============================================================================================

/// A channel's bit timings, as the host set them for its next start.
#[derive(Copy, Clone, Default)]
struct Timings {
    nominal: Option<can_chan::Timing>,
    data: Option<can_chan::Timing>,
}

/// Answers the vendor control requests. Never waits: `embassy-usb` calls it synchronously.
struct Control {
    timings: [Timings; 2],
}

impl Control {
    const fn new() -> Self {
        Self {
            timings: [Timings {
                nominal: None,
                data: None,
            }; 2],
        }
    }

    /// Takes both channels off the bus (the host is gone or starts over).
    fn reset_all(&mut self) {
        leds::identify_off_all();
        for (i, chan) in CHANNELS.iter().enumerate() {
            TIMESTAMPS[i].store(false, Ordering::Relaxed);
            if !chan.post(Ctrl::Reset) {
                warn!("gs_usb: CAN{}: reset not queued", i + 1);
            }
            ECHOES[i].lock(|s| s.borrow_mut().clear());
        }
    }

    fn mode(&mut self, ch: usize, mode: proto::Mode) -> OutResponse {
        let chan = &CHANNELS[ch];
        match mode {
            proto::Mode::Reset => {
                info!("gs_usb: CAN{}: reset", ch + 1);
                TIMESTAMPS[ch].store(false, Ordering::Relaxed);
                // The host frees its slots itself: no echoes come for the frames kept.
                ECHOES[ch].lock(|s| s.borrow_mut().clear());
                accepted(chan.post(Ctrl::Reset))
            }
            proto::Mode::Start(flags) => {
                let unsupported = flags.unsupported(MODE_FLAGS);
                if unsupported != 0 {
                    warn!("gs_usb: CAN{}: mode flags {=u32:#x} not supported", ch + 1, unsupported);
                    return OutResponse::Rejected;
                }
                let t = self.timings[ch];
                let (Some(nominal), data) = (t.nominal, t.data) else {
                    warn!("gs_usb: CAN{}: start without a bit timing", ch + 1);
                    return OutResponse::Rejected;
                };
                let data = match (flags.fd(), data) {
                    (false, _) => None,
                    (true, Some(d)) => Some(d),
                    (true, None) => {
                        warn!("gs_usb: CAN{}: CAN FD without a data bit timing", ch + 1);
                        return OutResponse::Rejected;
                    }
                };
                let config = can_chan::Config {
                    nominal,
                    data,
                    listen_only: flags.listen_only(),
                    loopback: flags.loopback(),
                    non_iso: false,
                    one_shot: flags.one_shot(),
                    bus_errors: flags.berr_reporting(),
                };
                info!("gs_usb: CAN{}: start, flags {=u32:#x}", ch + 1, flags.0);
                TIMESTAMPS[ch].store(flags.hw_timestamp(), Ordering::Relaxed);
                STARTED[ch].store(true, Ordering::Relaxed);
                ECHOES[ch].lock(|s| s.borrow_mut().clear());
                // Both or neither: the queue holds 4 requests, and the task empties it quickly.
                accepted(chan.post(Ctrl::Init(config)) && chan.post(Ctrl::Start))
            }
        }
    }
}

fn accepted(ok: bool) -> OutResponse {
    if ok {
        OutResponse::Accepted
    } else {
        warn!("gs_usb: channel request queue full");
        OutResponse::Rejected
    }
}

/// A bit timing from the host as `can_chan` takes it, if it's within `limits`.
fn timing(t: proto::BitTiming, limits: &BitTimingLimits) -> Option<can_chan::Timing> {
    let tseg1 = u8::try_from(t.tseg1()?).ok()?;
    let (tseg2, sjw, brp) = (
        u8::try_from(t.phase_seg2).ok()?,
        u8::try_from(t.sjw).ok()?,
        u16::try_from(t.brp).ok()?,
    );
    can::BitTiming::new(brp, tseg1, tseg2, sjw)
        .is_within(limits)
        .then_some(can_chan::Timing {
            brp,
            sjw: sjw as u16,
            tseg1: tseg1 as u16,
            tseg2: tseg2 as u16,
        })
}

/// The limits as `BT_CONST` reports them.
fn limits(l: &BitTimingLimits) -> proto::TimingLimits {
    proto::TimingLimits {
        tseg1_min: l.phase_seg_1_min as u32,
        tseg1_max: l.phase_seg_1_max as u32,
        tseg2_min: l.phase_seg_2_min as u32,
        tseg2_max: l.phase_seg_2_max as u32,
        sjw_max: l.sjw_max as u32,
        brp_min: 1,
        brp_max: l.prescaler_max as u32,
        brp_inc: 1,
    }
}

/// The channel a request names in `wValue`, if there is one.
fn channel(req: &Request) -> Option<usize> {
    let ch = req.value as usize;
    (ch < CHANNELS.len()).then_some(ch)
}

fn ours(req: &Request) -> bool {
    req.request_type == RequestType::Vendor && req.recipient == Recipient::Interface && req.index == 0
}

impl Handler for Control {
    fn configured(&mut self, configured: bool) {
        if !configured {
            self.reset_all();
        }
    }

    fn reset(&mut self) {
        self.reset_all();
    }

    fn control_out(&mut self, req: Request, data: &[u8]) -> Option<OutResponse> {
        if !ours(&req) {
            return None;
        }
        let r = proto::Request::from_u8(req.request);
        let ch = channel(&req);
        Some(match (r, ch) {
            (Some(proto::Request::HostFormat), _) => {
                if proto::host_format_is_le(data) {
                    OutResponse::Accepted
                } else {
                    warn!("gs_usb: host format {=[u8]:02x} not supported", data);
                    OutResponse::Rejected
                }
            }
            (Some(proto::Request::BitTiming), Some(ch)) => {
                match proto::parse_bit_timing(data).and_then(|t| timing(t, &can::NOMINAL_LIMITS)) {
                    Some(t) => {
                        debug!("gs_usb: CAN{}: bit timing {}", ch + 1, t);
                        self.timings[ch].nominal = Some(t);
                        OutResponse::Accepted
                    }
                    None => {
                        warn!("gs_usb: CAN{}: bad bit timing {=[u8]:02x}", ch + 1, data);
                        OutResponse::Rejected
                    }
                }
            }
            (Some(proto::Request::DataBitTiming), Some(ch)) => {
                match proto::parse_bit_timing(data).and_then(|t| timing(t, &can::DATA_LIMITS)) {
                    Some(t) => {
                        debug!("gs_usb: CAN{}: data bit timing {}", ch + 1, t);
                        self.timings[ch].data = Some(t);
                        OutResponse::Accepted
                    }
                    None => {
                        warn!("gs_usb: CAN{}: bad data bit timing {=[u8]:02x}", ch + 1, data);
                        OutResponse::Rejected
                    }
                }
            }
            (Some(proto::Request::Identify), Some(ch)) => match proto::parse_identify(data) {
                Some(on) => {
                    info!("gs_usb: CAN{}: identify {}", ch + 1, on);
                    leds::identify(ch, on);
                    OutResponse::Accepted
                }
                None => {
                    warn!("gs_usb: CAN{}: bad identify {=[u8]:02x}", ch + 1, data);
                    OutResponse::Rejected
                }
            },
            (Some(proto::Request::Mode), Some(ch)) => match proto::parse_mode(data) {
                Some(m) => self.mode(ch, m),
                None => {
                    warn!("gs_usb: CAN{}: bad mode {=[u8]:02x}", ch + 1, data);
                    OutResponse::Rejected
                }
            },
            _ => {
                warn!(
                    "gs_usb: OUT request {} (value {}) not supported",
                    req.request, req.value
                );
                OutResponse::Rejected
            }
        })
    }

    fn control_in<'a>(&'a mut self, req: Request, buf: &'a mut [u8]) -> Option<InResponse<'a>> {
        if !ours(&req) {
            return None;
        }
        let r = proto::Request::from_u8(req.request);
        let ch = channel(&req);
        let reply = |buf: &'a mut [u8], r: &[u8]| {
            buf[..r.len()].copy_from_slice(r);
            InResponse::Accepted(&buf[..r.len()])
        };
        Some(match (r, ch) {
            (Some(proto::Request::DeviceConfig), _) => {
                info!("gs_usb: device config");
                reply(
                    buf,
                    &proto::device_config_reply(CHANNELS.len() as u8, SW_VERSION, HW_VERSION),
                )
            }
            (Some(proto::Request::BtConst), Some(_)) => reply(
                buf,
                &proto::bt_const_reply(FEATURES, can_chan::CAN_CLOCK_HZ, &limits(&can::NOMINAL_LIMITS)),
            ),
            (Some(proto::Request::BtConstExt), Some(_)) => reply(
                buf,
                &proto::bt_const_ext_reply(
                    FEATURES,
                    can_chan::CAN_CLOCK_HZ,
                    &limits(&can::NOMINAL_LIMITS),
                    &limits(&can::DATA_LIMITS),
                ),
            ),
            (Some(proto::Request::GetState), Some(ch)) => {
                let s = CHANNELS[ch].bus_status();
                let state = match s.state {
                    None => proto::CanState::Stopped,
                    Some(BusState::ErrorActive) => proto::CanState::ErrorActive,
                    Some(BusState::ErrorWarning) => proto::CanState::ErrorWarning,
                    Some(BusState::ErrorPassive) => proto::CanState::ErrorPassive,
                    Some(BusState::BusOff) => proto::CanState::BusOff,
                };
                reply(buf, &proto::state_reply(state, s.tec, s.rec))
            }
            (Some(proto::Request::Timestamp), _) => reply(buf, &timestamp_now().to_le_bytes()),
            _ => {
                warn!("gs_usb: IN request {} (value {}) not supported", req.request, req.value);
                InResponse::Rejected
            }
        })
    }
}

/// The device's microsecond clock, as frames carry it (wraps every 71 minutes; the driver keeps track).
fn timestamp_now() -> u32 {
    Timestamp::now().0
}

// ==== Frames ==========================================================================================================

/// Reads frames to send on 0x02 (one per transfer) and queues each for its channel.
#[embassy_executor::task]
async fn out_task(mut ep: EpOut) -> ! {
    let mut buf = [0u8; MPS as usize];
    loop {
        ep.wait_enabled().await;
        info!("gs_usb: configured");
        loop {
            match ep.read_transfer(&mut buf).await {
                Ok(n) => transmit(&buf[..n]).await,
                Err(e) => {
                    info!("gs_usb: 0x02 {}", e);
                    break;
                }
            }
        }
    }
}

/// Queues a frame from the host. Waits while its channel's queue is full (0x02 isn't read meanwhile).
async fn transmit(b: &[u8]) {
    let f = match proto::parse_host_frame(b) {
        Ok(f) => f,
        Err(e) => {
            warn!("gs_usb: bad frame ({} bytes): {}", b.len(), e);
            return;
        }
    };
    let Some(chan) = CHANNELS.get(f.channel as usize) else {
        warn!("gs_usb: frame for channel {}", f.channel);
        return;
    };
    // Kept for its echo, whatever becomes of it (sent, dropped or refused).
    if !ECHOES[f.channel as usize].lock(|s| s.borrow_mut().insert(&f)) {
        debug!("gs_usb: CAN{}: echo store full, echo without the frame", f.channel + 1);
    }
    // A remote frame's DLC is its length; a classic DLC above 8 (Linux's len8_dlc) sends 8 bytes, with DLC 8.
    let len = if f.remote() { f.dlc.min(8) } else { f.data.len() as u8 };
    let frame = if f.error() {
        None
    } else {
        can_chan::make_frame(f.id(), f.extended(), f.remote(), f.fd(), f.brs(), len, f.data)
    };
    match frame {
        Some(frame) => {
            chan.tx
                .send(TxRequest {
                    frame,
                    tag: Some(f.echo_id),
                })
                .await
        }
        None => {
            // Not sendable: report it dropped, so that its echo frees the host's slot.
            warn!(
                "gs_usb: CAN{}: frame refused (can_id {=u32:#x})",
                f.channel + 1,
                f.can_id
            );
            chan.events
                .send(Event::Dropped {
                    sent: can_chan::Sent { fd: f.fd() },
                    tag: f.echo_id,
                    reason: DropReason::Failed,
                    ts: Timestamp::now(),
                })
                .await;
        }
    }
}

/// Sends both channels' events on 0x81, one frame per transfer, taking the channels in turn when both have some.
#[embassy_executor::task]
async fn in_task(mut ep: EpIn) -> ! {
    let mut out = InFrames::new();
    // Per channel: the bus state last reported, to tell a restart after bus-off.
    let mut last_state: [Option<BusState>; 2] = [None, None];
    let mut first = 0;
    loop {
        ep.wait_enabled().await;
        'transfers: loop {
            let other = 1 - first;
            // Wait for a channel with events, then take one: the event (80 bytes) is moved once, not through the
            // select's result as well.
            let ch = poll_fn(|cx| {
                if CHANNELS[first].events.poll_ready_to_receive(cx).is_ready() {
                    Poll::Ready(first)
                } else if CHANNELS[other].events.poll_ready_to_receive(cx).is_ready() {
                    Poll::Ready(other)
                } else {
                    Poll::Pending
                }
            })
            .await;
            // Only this task takes events (and the channel task when it drains the queue on a reset).
            let Ok(ev) = CHANNELS[ch].events.try_receive() else {
                continue;
            };
            first = 1 - ch;
            if STARTED[ch].swap(false, Ordering::Relaxed) {
                last_state[ch] = None;
            }
            out.clear();
            write_event(&ev, ch, &mut last_state[ch], &mut out);
            for frame in out.frames() {
                // At most 80 bytes: never a multiple of 512, so never a zero-length packet.
                if let Err(e) = ep.write_transfer(frame, false).await {
                    info!("gs_usb: 0x81 {}", e);
                    break 'transfers;
                }
            }
        }
        last_state = [None, None];
    }
}

/// The frames one event becomes: none, one, or two (an error frame, then an echo or a state change).
struct InFrames {
    bufs: [[u8; proto::MAX_IN_LEN]; 2],
    lens: [usize; 2],
    count: usize,
}

impl InFrames {
    const fn new() -> Self {
        Self {
            bufs: [[0; proto::MAX_IN_LEN]; 2],
            lens: [0; 2],
            count: 0,
        }
    }

    fn clear(&mut self) {
        self.count = 0;
    }

    /// Adds a frame, written by `write` (which returns its length).
    fn push(&mut self, write: impl FnOnce(&mut [u8; proto::MAX_IN_LEN]) -> usize) {
        self.lens[self.count] = write(&mut self.bufs[self.count]);
        self.count += 1;
    }

    fn frames(&self) -> impl Iterator<Item = &[u8]> {
        self.bufs.iter().zip(self.lens).take(self.count).map(|(b, n)| &b[..n])
    }
}

fn counters(c: &can::ErrorCounters) -> proto::Counters {
    proto::Counters {
        tec: c.tx,
        rec: c.rx,
        rx_passive: c.rx_passive,
    }
}

fn protocol_errors(e: can::ProtocolErrors) -> proto::ProtocolErrors {
    use can::ProtocolError as P;
    proto::ProtocolErrors {
        stuff: e.contains(P::Stuff),
        form: e.contains(P::Form),
        ack: e.contains(P::Ack),
        bit0: e.contains(P::Bit0),
        bit1: e.contains(P::Bit1),
        crc: e.contains(P::Crc),
    }
}

fn can_state(s: BusState) -> proto::CanState {
    match s {
        BusState::ErrorActive => proto::CanState::ErrorActive,
        BusState::ErrorWarning => proto::CanState::ErrorWarning,
        BusState::ErrorPassive => proto::CanState::ErrorPassive,
        BusState::BusOff => proto::CanState::BusOff,
    }
}

/// Writes the frames for channel `ch`'s event into `out`. `last_state` is the bus state last reported for `ch`.
///
/// - received frame: the frame, with the overflow flag if frames were lost since the last one;
/// - echo: the echo (the driver reads only `echo_id` and the timestamp);
/// - dropped frame: an error frame naming the reason (`TX_TIMEOUT`, with `ACK` for an ACK timeout), then its echo,
///   which frees the host's slot (the driver counts it as sent: it has no other way);
/// - state change: an error frame (`CRTL` or `BUSOFF`, with TEC/REC); leaving bus-off: `RESTARTED` first;
/// - protocol errors: one error frame for both phases.
fn write_event(ev: &Event, ch: usize, last_state: &mut Option<BusState>, out: &mut InFrames) {
    let ts = |t: Timestamp| TIMESTAMPS[ch].load(Ordering::Relaxed).then_some(t.0);
    let channel = ch as u8;
    match ev {
        Event::Rx { frame, ts: t } => out.push(|out| {
            let (id, extended) = match frame.id() {
                Id::Standard(s) => (s.as_raw() as u32, false),
                Id::Extended(x) => (x.as_raw(), true),
            };
            let mut flags = overflow(ch);
            if frame.is_fd() {
                flags |= proto::frame_flag::FD;
            }
            if frame.bit_rate_switching() {
                flags |= proto::frame_flag::BRS;
            }
            if frame.error_state_indicator() {
                flags |= proto::frame_flag::ESI;
            }
            let h = proto::Header {
                echo_id: proto::ECHO_ID_RX,
                can_id: proto::make_can_id(id, extended, frame.is_remote_frame()),
                dlc: frame.dlc(),
                channel,
                flags,
            };
            let data = if frame.is_remote_frame() { &[][..] } else { frame.data() };
            proto::write_frame(out, &h, data, ts(*t))
        }),
        Event::Echo { sent, tag, ts: t } => echo(out, ch, *tag, sent.fd, ts(*t)),
        Event::Dropped {
            sent,
            tag,
            reason,
            ts: t,
        } => {
            let reason = match reason {
                DropReason::AckTimeout => proto::DropReason::AckTimeout,
                DropReason::BusOff => proto::DropReason::BusOff,
                DropReason::Failed => proto::DropReason::Failed,
            };
            let s = CHANNELS[ch].bus_status();
            let c = proto::Counters {
                tec: s.tec,
                rec: s.rec,
                rx_passive: false,
            };
            let e = proto::ErrorFrame::dropped(reason, c);
            out.push(|out| proto::write_error(out, channel, &e, overflow(ch), ts(*t)));
            echo(out, ch, *tag, sent.fd, ts(*t));
        }
        Event::State {
            state,
            counters: c,
            ts: t,
        } => {
            let was_bus_off = *last_state == Some(BusState::BusOff);
            *last_state = Some(*state);
            if was_bus_off && *state != BusState::BusOff {
                let e = proto::ErrorFrame::restarted();
                out.push(|out| proto::write_error(out, channel, &e, overflow(ch), ts(*t)));
                if *state == BusState::ErrorActive {
                    // `RESTARTED` already puts the driver's state back to error active.
                    return;
                }
            }
            if let Some(e) = proto::ErrorFrame::state_change(can_state(*state), counters(c)) {
                out.push(|out| proto::write_error(out, channel, &e, overflow(ch), ts(*t)));
            }
        }
        Event::BusError {
            nominal,
            data,
            counters: c,
            ts: t,
        } => {
            if let Some(e) =
                proto::ErrorFrame::bus_error(protocol_errors(*nominal), protocol_errors(*data), counters(c))
            {
                out.push(|out| proto::write_error(out, channel, &e, overflow(ch), ts(*t)));
            }
        }
    }
}

/// Adds the echo of channel `ch`'s frame `echo_id` to `out`, with the frame as the host sent it if it was kept.
fn echo(out: &mut InFrames, ch: usize, echo_id: u32, fd: bool, ts: Option<u32>) {
    ECHOES[ch].lock(|s| {
        let mut store = s.borrow_mut();
        let store: &mut proto::EchoStore<ECHO_SLOTS> = &mut store;
        store.take(echo_id, |f| {
            out.push(|out| proto::write_echo(out, echo_id, ch as u8, fd, f, ts))
        })
    });
}

/// [`proto::frame_flag::OVERFLOW`] if channel `ch` lost received frames since the last frame sent to the host.
fn overflow(ch: usize) -> u8 {
    if CHANNELS[ch].take_lost() > 0 {
        proto::frame_flag::OVERFLOW
    } else {
        0
    }
}

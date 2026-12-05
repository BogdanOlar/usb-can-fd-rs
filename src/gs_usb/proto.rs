//! The `gs_usb` protocol as Linux's `gs_usb` driver speaks it, with no hardware access.
//!
//! Host tests, without the embedded dependencies:
//! `rustc --edition 2024 --test src/gs_usb/proto.rs -o target/gs-usb-proto-test && target/gs-usb-proto-test`
//!
//! There is no written specification: the driver (`drivers/net/can/usb/gs_usb.c` in Linux) defines the protocol, and
//! the error frames follow `linux/can/error.h`. Everything is little endian.
//!
//! - **Control requests** (vendor, to the interface): the requests in [`Request`], each with a fixed-size payload. The
//!   driver refuses a reply shorter than the size it asks for.
//! - **Frames**, one per bulk transfer each way: a 12-byte header, then 8 (classic) or 64 (CAN FD) data bytes, then,
//!   only from the device and only with hardware timestamps on, a 32-bit microsecond timestamp. The host's frames
//!   are 76 bytes in CAN FD mode, classic ones included, and 20 otherwise; one more with the LPC546xx quirk
//!   ([`feature::REQ_USB_QUIRK_LPC546XX`]).

/// Bytes before the data.
pub const HEADER_LEN: usize = 12;
/// Data bytes of a classic frame.
pub const CLASSIC_DATA_LEN: usize = 8;
/// Data bytes of a CAN FD frame.
pub const FD_DATA_LEN: usize = 64;
/// The timestamp after the data.
pub const TIMESTAMP_LEN: usize = 4;
/// The longest frame to the host: CAN FD with a timestamp.
pub const MAX_IN_LEN: usize = HEADER_LEN + FD_DATA_LEN + TIMESTAMP_LEN;

/// `echo_id` of a received frame (an echo carries the sent frame's `echo_id`).
pub const ECHO_ID_RX: u32 = 0xFFFF_FFFF;
/// The byte order word `HOST_FORMAT` carries (little endian, the only one supported).
pub const HOST_FORMAT_LE: u32 = 0x0000_BEEF;

/// The control requests this firmware answers (`bRequest`).
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(not(test), derive(defmt::Format))]
pub enum Request {
    /// OUT, 4 bytes: the host's byte order ([`HOST_FORMAT_LE`]). `wValue` = 1.
    HostFormat = 0,
    /// OUT, 20 bytes: the nominal bit timing ([`BitTiming`]). `wValue` = channel.
    BitTiming = 1,
    /// OUT, 8 bytes: start or reset a channel ([`Mode`]). `wValue` = channel.
    Mode = 2,
    /// IN, 40 bytes: features, CAN clock, nominal timing limits ([`bt_const_reply`]). `wValue` = channel.
    BtConst = 4,
    /// IN, 12 bytes: channel count, versions ([`device_config_reply`]). `wValue` = 1.
    DeviceConfig = 5,
    /// IN, 4 bytes: the device's microsecond clock.
    Timestamp = 6,
    /// OUT, 4 bytes: blink the channel's LED or stop ([`parse_identify`]). `wValue` = channel.
    Identify = 7,
    /// OUT, 20 bytes: the data phase bit timing ([`BitTiming`]). `wValue` = channel.
    DataBitTiming = 10,
    /// IN, 72 bytes: [`Request::BtConst`] plus the data phase limits ([`bt_const_ext_reply`]). `wValue` = channel.
    BtConstExt = 11,
    /// IN, 12 bytes: bus state and error counters ([`state_reply`]). `wValue` = channel.
    GetState = 14,
}

impl Request {
    /// The request with this `bRequest`, if this firmware answers it.
    pub fn from_u8(b: u8) -> Option<Self> {
        Some(match b {
            0 => Self::HostFormat,
            1 => Self::BitTiming,
            2 => Self::Mode,
            4 => Self::BtConst,
            5 => Self::DeviceConfig,
            6 => Self::Timestamp,
            7 => Self::Identify,
            10 => Self::DataBitTiming,
            11 => Self::BtConstExt,
            14 => Self::GetState,
            _ => return None,
        })
    }
}

/// Feature bits in [`Request::BtConst`]'s reply. Only those this firmware may report; the driver knows bits 0..13.
pub mod feature {
    pub const LISTEN_ONLY: u32 = 1 << 0;
    pub const LOOP_BACK: u32 = 1 << 1;
    pub const ONE_SHOT: u32 = 1 << 3;
    pub const HW_TIMESTAMP: u32 = 1 << 4;
    /// `IDENTIFY` ([`super::Request::Identify`]); the driver keeps it only with `sw_version` > 1.
    pub const IDENTIFY: u32 = 1 << 5;
    pub const FD: u32 = 1 << 8;
    /// The host adds one byte to each frame it sends, so that no frame's length triggers erratum USB.15.
    pub const REQ_USB_QUIRK_LPC546XX: u32 = 1 << 9;
    pub const BT_CONST_EXT: u32 = 1 << 10;
    pub const BERR_REPORTING: u32 = 1 << 12;
    pub const GET_STATE: u32 = 1 << 13;
}

/// Flag bits in [`Mode::Start`] (the same bit numbers as the features).
pub mod mode_flag {
    pub const LISTEN_ONLY: u32 = 1 << 0;
    pub const LOOP_BACK: u32 = 1 << 1;
    /// Not supported (the M_CAN has no triple sampling): only the tests use it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub const TRIPLE_SAMPLE: u32 = 1 << 2;
    pub const ONE_SHOT: u32 = 1 << 3;
    pub const HW_TIMESTAMP: u32 = 1 << 4;
    pub const FD: u32 = 1 << 8;
    pub const BERR_REPORTING: u32 = 1 << 12;
}

/// Flag bits in a frame header.
pub mod frame_flag {
    /// Received frames were lost before this one (the driver reports an RX overflow).
    pub const OVERFLOW: u8 = 1 << 0;
    pub const FD: u8 = 1 << 1;
    pub const BRS: u8 = 1 << 2;
    pub const ESI: u8 = 1 << 3;
}

/// Flags and masks of `can_id`, as in `linux/can.h`.
pub mod can_id {
    /// Extended (29-bit) identifier.
    pub const EFF_FLAG: u32 = 0x8000_0000;
    /// Remote frame.
    pub const RTR_FLAG: u32 = 0x4000_0000;
    /// Error frame: the rest of `can_id` holds the error class ([`super::err`]).
    pub const ERR_FLAG: u32 = 0x2000_0000;
    pub const SFF_MASK: u32 = 0x0000_07FF;
    pub const EFF_MASK: u32 = 0x1FFF_FFFF;
}

/// Error classes (in `can_id`) and data bytes of error frames, as in `linux/can/error.h`.
pub mod err {
    /// Error frames are classic frames with 8 data bytes.
    pub const DLC: u8 = 8;

    pub const TX_TIMEOUT: u32 = 0x0001;
    /// Controller problems: `data[1]`.
    pub const CRTL: u32 = 0x0004;
    /// Protocol violations: `data[2]` (type), `data[3]` (location).
    pub const PROT: u32 = 0x0008;
    /// No ACK received on transmission.
    pub const ACK: u32 = 0x0020;
    pub const BUSOFF: u32 = 0x0040;
    pub const BUSERROR: u32 = 0x0080;
    pub const RESTARTED: u32 = 0x0100;
    /// TEC in `data[6]`, REC in `data[7]`.
    pub const CNT: u32 = 0x0200;

    // data[1]
    pub const CRTL_RX_WARNING: u8 = 0x04;
    pub const CRTL_TX_WARNING: u8 = 0x08;
    pub const CRTL_RX_PASSIVE: u8 = 0x10;
    pub const CRTL_TX_PASSIVE: u8 = 0x20;
    pub const CRTL_ACTIVE: u8 = 0x40;

    // data[2]
    pub const PROT_FORM: u8 = 0x02;
    pub const PROT_STUFF: u8 = 0x04;
    pub const PROT_BIT0: u8 = 0x08;
    pub const PROT_BIT1: u8 = 0x10;
    pub const PROT_TX: u8 = 0x80;

    // data[3]
    pub const PROT_LOC_CRC_SEQ: u8 = 0x08;
    pub const PROT_LOC_ACK: u8 = 0x19;
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn put32(out: &mut [u8], at: usize, v: u32) {
    out[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

// ==== Control requests ===============================================================================================

/// Whether a `HOST_FORMAT` payload asks for little endian.
pub fn host_format_is_le(p: &[u8]) -> bool {
    p.len() == 4 && le32(p, 0) == HOST_FORMAT_LE
}

/// Length of the `DEVICE_CONFIG` reply.
pub const DEVICE_CONFIG_LEN: usize = 12;

/// The `DEVICE_CONFIG` reply. `channels` >= 1. The driver keeps the identify feature only with `sw_version` > 1.
pub fn device_config_reply(channels: u8, sw_version: u32, hw_version: u32) -> [u8; DEVICE_CONFIG_LEN] {
    let mut out = [0u8; DEVICE_CONFIG_LEN];
    out[3] = channels - 1;
    put32(&mut out, 4, sw_version);
    put32(&mut out, 8, hw_version);
    out
}

/// Timing limits, in time quanta, as `BT_CONST` reports them. TSEG1 is `prop_seg` + `phase_seg1`.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct TimingLimits {
    pub tseg1_min: u32,
    pub tseg1_max: u32,
    pub tseg2_min: u32,
    pub tseg2_max: u32,
    pub sjw_max: u32,
    pub brp_min: u32,
    pub brp_max: u32,
    pub brp_inc: u32,
}

impl TimingLimits {
    fn put(&self, out: &mut [u8], at: usize) {
        let v = [
            self.tseg1_min,
            self.tseg1_max,
            self.tseg2_min,
            self.tseg2_max,
            self.sjw_max,
            self.brp_min,
            self.brp_max,
            self.brp_inc,
        ];
        for (i, v) in v.into_iter().enumerate() {
            put32(out, at + 4 * i, v);
        }
    }
}

/// Length of the `BT_CONST` reply.
pub const BT_CONST_LEN: usize = 40;
/// Length of the `BT_CONST_EXT` reply.
pub const BT_CONST_EXT_LEN: usize = 72;

/// The `BT_CONST` reply: features ([`feature`]), the CAN clock in Hz, the nominal limits.
pub fn bt_const_reply(features: u32, clock_hz: u32, nominal: &TimingLimits) -> [u8; BT_CONST_LEN] {
    let mut out = [0u8; BT_CONST_LEN];
    put32(&mut out, 0, features);
    put32(&mut out, 4, clock_hz);
    nominal.put(&mut out, 8);
    out
}

/// The `BT_CONST_EXT` reply: the `BT_CONST` reply, then the data phase limits.
pub fn bt_const_ext_reply(
    features: u32,
    clock_hz: u32,
    nominal: &TimingLimits,
    data: &TimingLimits,
) -> [u8; BT_CONST_EXT_LEN] {
    let mut out = [0u8; BT_CONST_EXT_LEN];
    out[..BT_CONST_LEN].copy_from_slice(&bt_const_reply(features, clock_hz, nominal));
    data.put(&mut out, BT_CONST_LEN);
    out
}

/// A bit timing from `BITTIMING` or `DATA_BITTIMING`, in time quanta of the clock `BT_CONST` reports.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(not(test), derive(defmt::Format))]
pub struct BitTiming {
    pub prop_seg: u32,
    pub phase_seg1: u32,
    pub phase_seg2: u32,
    pub sjw: u32,
    pub brp: u32,
}

impl BitTiming {
    /// TSEG1: the propagation segment and phase segment 1 together (`None` on overflow).
    pub fn tseg1(&self) -> Option<u32> {
        self.prop_seg.checked_add(self.phase_seg1)
    }
}

/// Parses a `BITTIMING` or `DATA_BITTIMING` payload (20 bytes).
pub fn parse_bit_timing(p: &[u8]) -> Option<BitTiming> {
    (p.len() == 20).then(|| BitTiming {
        prop_seg: le32(p, 0),
        phase_seg1: le32(p, 4),
        phase_seg2: le32(p, 8),
        sjw: le32(p, 12),
        brp: le32(p, 16),
    })
}

/// A `MODE` request.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(not(test), derive(defmt::Format))]
pub enum Mode {
    /// Take the channel off the bus. The driver forgets the frames it had in flight.
    Reset,
    /// Put the channel on the bus, with these flags ([`mode_flag`]).
    Start(ModeFlags),
}

/// [`Mode::Start`]'s flags.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(not(test), derive(defmt::Format))]
pub struct ModeFlags(pub u32);

impl ModeFlags {
    pub fn listen_only(self) -> bool {
        self.0 & mode_flag::LISTEN_ONLY != 0
    }
    pub fn loopback(self) -> bool {
        self.0 & mode_flag::LOOP_BACK != 0
    }
    pub fn one_shot(self) -> bool {
        self.0 & mode_flag::ONE_SHOT != 0
    }
    pub fn hw_timestamp(self) -> bool {
        self.0 & mode_flag::HW_TIMESTAMP != 0
    }
    pub fn fd(self) -> bool {
        self.0 & mode_flag::FD != 0
    }
    pub fn berr_reporting(self) -> bool {
        self.0 & mode_flag::BERR_REPORTING != 0
    }
    /// The flags outside `supported` (a mask of [`mode_flag`] bits).
    pub fn unsupported(self, supported: u32) -> u32 {
        self.0 & !supported
    }
}

/// Parses a `MODE` payload (8 bytes: mode, flags). `None` if malformed or the mode is unknown.
pub fn parse_mode(p: &[u8]) -> Option<Mode> {
    if p.len() != 8 {
        return None;
    }
    match le32(p, 0) {
        0 => Some(Mode::Reset),
        1 => Some(Mode::Start(ModeFlags(le32(p, 4)))),
        _ => None,
    }
}

/// Parses an `IDENTIFY` payload (4 bytes: 0 = off, 1 = on). `None` if malformed.
pub fn parse_identify(p: &[u8]) -> Option<bool> {
    if p.len() != 4 {
        return None;
    }
    match le32(p, 0) {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// A channel's state, as `GET_STATE` reports it (Linux's `enum can_state`).
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
#[cfg_attr(not(test), derive(defmt::Format))]
pub enum CanState {
    ErrorActive = 0,
    ErrorWarning = 1,
    ErrorPassive = 2,
    BusOff = 3,
    /// Not started.
    Stopped = 4,
}

/// Length of the `GET_STATE` reply.
pub const STATE_LEN: usize = 12;

/// The `GET_STATE` reply. Note the order: REC before TEC.
pub fn state_reply(state: CanState, tec: u8, rec: u8) -> [u8; STATE_LEN] {
    let mut out = [0u8; STATE_LEN];
    put32(&mut out, 0, state as u32);
    put32(&mut out, 4, rec as u32);
    put32(&mut out, 8, tec as u32);
    out
}

// ==== Frames from the host ===========================================================================================

/// Why a frame from the host was refused.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(not(test), derive(defmt::Format))]
pub enum FrameError {
    /// Shorter than its header and data.
    Short,
    /// A CAN FD DLC above 15.
    BadDlc,
    /// [`ECHO_ID_RX`]: its echo would look like a received frame.
    BadEchoId,
}

/// A frame to send, as the host wrote it.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct HostFrame<'a> {
    /// Comes back in the frame's echo. The driver uses 0..9 per channel.
    pub echo_id: u32,
    /// With [`can_id`] flags.
    pub can_id: u32,
    /// Raw: a classic frame's DLC may be 9..15 (8 data bytes, Linux's `len8_dlc`).
    pub dlc: u8,
    pub channel: u8,
    /// [`frame_flag`] bits.
    pub flags: u8,
    /// The data bytes the DLC covers (none for a remote frame).
    pub data: &'a [u8],
}

impl HostFrame<'_> {
    pub fn extended(&self) -> bool {
        self.can_id & can_id::EFF_FLAG != 0
    }
    pub fn remote(&self) -> bool {
        self.can_id & can_id::RTR_FLAG != 0
    }
    /// An error frame: hosts don't send these; the firmware should refuse it.
    pub fn error(&self) -> bool {
        self.can_id & can_id::ERR_FLAG != 0
    }
    /// The identifier, without flags: 29 bits if [`Self::extended`], else 11.
    pub fn id(&self) -> u32 {
        if self.extended() {
            self.can_id & can_id::EFF_MASK
        } else {
            self.can_id & can_id::SFF_MASK
        }
    }
    pub fn fd(&self) -> bool {
        self.flags & frame_flag::FD != 0
    }
    pub fn brs(&self) -> bool {
        self.flags & frame_flag::BRS != 0
    }
    /// Not used yet: the firmware doesn't set ESI on frames it sends.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn esi(&self) -> bool {
        self.flags & frame_flag::ESI != 0
    }
}

/// Data bytes for a CAN FD DLC (`None` above 15).
pub fn fd_dlc_to_len(dlc: u8) -> Option<usize> {
    const LEN: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 12, 16, 20, 24, 32, 48, 64];
    LEN.get(dlc as usize).map(|&l| l as usize)
}

/// Parses a frame from the host. Bytes after the data are ignored: the rest of the data area, and the LPC546xx
/// quirk byte.
pub fn parse_host_frame(buf: &[u8]) -> Result<HostFrame<'_>, FrameError> {
    if buf.len() < HEADER_LEN {
        return Err(FrameError::Short);
    }
    let (echo_id, can_id, dlc, channel, flags) = (le32(buf, 0), le32(buf, 4), buf[8], buf[9], buf[10]);
    if echo_id == ECHO_ID_RX {
        return Err(FrameError::BadEchoId);
    }
    let len = if flags & frame_flag::FD != 0 {
        fd_dlc_to_len(dlc).ok_or(FrameError::BadDlc)?
    } else if can_id & can_id::RTR_FLAG != 0 {
        0
    } else {
        (dlc as usize).min(CLASSIC_DATA_LEN)
    };
    let data = buf.get(HEADER_LEN..HEADER_LEN + len).ok_or(FrameError::Short)?;
    Ok(HostFrame {
        echo_id,
        can_id,
        dlc,
        channel,
        flags,
        data,
    })
}

// ==== Frames to the host =============================================================================================

/// The header of a frame to the host.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Header {
    /// [`ECHO_ID_RX`] for a received frame, the sent frame's `echo_id` for its echo.
    pub echo_id: u32,
    /// With [`can_id`] flags.
    pub can_id: u32,
    pub dlc: u8,
    pub channel: u8,
    /// [`frame_flag`] bits. [`frame_flag::FD`] chooses the length, and where the driver reads the timestamp.
    pub flags: u8,
}

/// `can_id` for an identifier and its flags.
pub fn make_can_id(id: u32, extended: bool, remote: bool) -> u32 {
    let mut v = if extended {
        (id & can_id::EFF_MASK) | can_id::EFF_FLAG
    } else {
        id & can_id::SFF_MASK
    };
    if remote {
        v |= can_id::RTR_FLAG;
    }
    v
}

/// Length of a frame to the host: the whole data area (8 or 64 bytes) and the timestamp if they're on, as the
/// driver expects (with timestamps it reads them at a fixed offset, echoes included).
pub fn in_frame_len(fd: bool, timestamp: bool) -> usize {
    let data = if fd { FD_DATA_LEN } else { CLASSIC_DATA_LEN };
    HEADER_LEN + data + if timestamp { TIMESTAMP_LEN } else { 0 }
}

/// Writes a frame to the host; returns its length ([`in_frame_len`]). `data` (at most the data area) is followed by
/// zeros up to the end of the data area.
pub fn write_frame(out: &mut [u8; MAX_IN_LEN], h: &Header, data: &[u8], timestamp: Option<u32>) -> usize {
    let fd = h.flags & frame_flag::FD != 0;
    let area = if fd { FD_DATA_LEN } else { CLASSIC_DATA_LEN };
    let data = &data[..data.len().min(area)];
    put32(out, 0, h.echo_id);
    put32(out, 4, h.can_id);
    out[8] = h.dlc;
    out[9] = h.channel;
    out[10] = h.flags;
    out[11] = 0;
    out[HEADER_LEN..HEADER_LEN + data.len()].copy_from_slice(data);
    out[HEADER_LEN + data.len()..HEADER_LEN + area].fill(0);
    if let Some(ts) = timestamp {
        put32(out, HEADER_LEN + area, ts);
    }
    in_frame_len(fd, timestamp.is_some())
}

/// Writes a sent frame's echo: the frame as the host sent it (`frame`), or, if it wasn't kept, only the header's
/// `echo_id`, channel and FD flag with zeros. Linux's driver reads only the `echo_id` and the timestamp (it keeps its
/// own copy of the frame); host software that reads devices directly (python-can's `gs_usb` interface, on Windows)
/// takes the sent frame from the echo. `fd` must match the sent frame (it says where the timestamp is).
pub fn write_echo(
    out: &mut [u8; MAX_IN_LEN],
    echo_id: u32,
    channel: u8,
    fd: bool,
    frame: Option<&EchoFrame>,
    timestamp: Option<u32>,
) -> usize {
    let fd_flag = if fd { frame_flag::FD } else { 0 };
    let (can_id, dlc, flags, data) = match frame {
        Some(f) => (
            f.can_id,
            f.dlc,
            (f.flags & !frame_flag::FD) | fd_flag,
            &f.data[..f.len as usize],
        ),
        None => (0, 0, fd_flag, &[][..]),
    };
    let h = Header {
        echo_id,
        can_id,
        dlc,
        channel,
        flags,
    };
    write_frame(out, &h, data, timestamp)
}

/// A frame as the host sent it, kept for its echo.
#[derive(Copy, Clone)]
pub struct EchoFrame {
    can_id: u32,
    dlc: u8,
    /// FD, BRS, ESI.
    flags: u8,
    len: u8,
    data: [u8; FD_DATA_LEN],
}

impl EchoFrame {
    const EMPTY: Self = Self {
        can_id: 0,
        dlc: 0,
        flags: 0,
        len: 0,
        data: [0; FD_DATA_LEN],
    };

    fn set(&mut self, f: &HostFrame) {
        let len = f.data.len().min(FD_DATA_LEN);
        self.can_id = f.can_id;
        self.dlc = f.dlc;
        self.flags = f.flags & (frame_flag::FD | frame_flag::BRS | frame_flag::ESI);
        self.len = len as u8;
        self.data[..len].copy_from_slice(&f.data[..len]);
    }
}

/// The frames sent but not echoed yet, for their echoes, up to `N`. Found by `echo_id`; with several under the same
/// `echo_id` (host software that doesn't number its frames, e.g. python-can's `gs_usb` always sends 0), the oldest
/// first: frames are sent, and echoed, in order.
pub struct EchoStore<const N: usize> {
    slots: [EchoSlot; N],
    /// Insertion counter: a slot's age is `next - seq`.
    next: u32,
}

#[derive(Copy, Clone)]
struct EchoSlot {
    used: bool,
    echo_id: u32,
    seq: u32,
    frame: EchoFrame,
}

impl<const N: usize> EchoStore<N> {
    pub const fn new() -> Self {
        Self {
            slots: [EchoSlot {
                used: false,
                echo_id: 0,
                seq: 0,
                frame: EchoFrame::EMPTY,
            }; N],
            next: 0,
        }
    }

    /// Keeps `f` for its echo; `false` if the store is full (its echo then carries no frame).
    pub fn insert(&mut self, f: &HostFrame) -> bool {
        let Some(s) = self.slots.iter_mut().find(|s| !s.used) else {
            return false;
        };
        s.used = true;
        s.echo_id = f.echo_id;
        s.seq = self.next;
        s.frame.set(f);
        self.next = self.next.wrapping_add(1);
        true
    }

    /// Removes the oldest frame kept under `echo_id` and passes it to `write` (`None` if there is none).
    pub fn take<R>(&mut self, echo_id: u32, write: impl FnOnce(Option<&EchoFrame>) -> R) -> R {
        let next = self.next;
        let oldest = self
            .slots
            .iter_mut()
            .filter(|s| s.used && s.echo_id == echo_id)
            .max_by_key(|s| next.wrapping_sub(s.seq));
        match oldest {
            Some(s) => {
                s.used = false;
                write(Some(&s.frame))
            }
            None => write(None),
        }
    }

    /// Forgets every frame (the channel was reset: no echoes will come for them).
    pub fn clear(&mut self) {
        for s in &mut self.slots {
            s.used = false;
        }
    }
}

/// Writes an error frame (a received classic frame with [`can_id::ERR_FLAG`]). `flags` may carry
/// [`frame_flag::OVERFLOW`].
pub fn write_error(
    out: &mut [u8; MAX_IN_LEN],
    channel: u8,
    e: &ErrorFrame,
    flags: u8,
    timestamp: Option<u32>,
) -> usize {
    let h = Header {
        echo_id: ECHO_ID_RX,
        can_id: e.can_id(),
        dlc: err::DLC,
        channel,
        flags: flags & !frame_flag::FD,
    };
    write_frame(out, &h, &e.data, timestamp)
}

// ==== Error frames ===================================================================================================

/// The error counters, as the controller reports them.
#[derive(Debug, Copy, Clone, Default, Eq, PartialEq)]
pub struct Counters {
    pub tec: u8,
    pub rec: u8,
    /// The receiver is error passive (REC may stop counting at 127).
    pub rx_passive: bool,
}

/// One phase's protocol errors since the last report.
#[derive(Debug, Copy, Clone, Default, Eq, PartialEq)]
pub struct ProtocolErrors {
    pub stuff: bool,
    pub form: bool,
    pub ack: bool,
    pub bit0: bool,
    pub bit1: bool,
    pub crc: bool,
}

impl ProtocolErrors {
    fn any(&self) -> bool {
        self.stuff || self.form || self.ack || self.bit0 || self.bit1 || self.crc
    }
}

/// Why a frame to send was dropped without being sent.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(not(test), derive(defmt::Format))]
pub enum DropReason {
    /// Nobody acknowledged it in time.
    AckTimeout,
    /// The controller went bus-off (reported on its own, once).
    BusOff,
    /// A one-shot attempt failed (an error, or lost arbitration).
    Failed,
}

/// An error frame: the error class (`can_id` without [`can_id::ERR_FLAG`]) and the 8 data bytes.
#[derive(Debug, Copy, Clone, Default, Eq, PartialEq)]
pub struct ErrorFrame {
    /// [`err`] class bits.
    pub class: u32,
    pub data: [u8; 8],
}

/// The error state one counter puts a node in.
fn counter_state(count: u8, passive: bool) -> CanState {
    if passive || count >= 128 {
        CanState::ErrorPassive
    } else if count >= 96 {
        CanState::ErrorWarning
    } else {
        CanState::ErrorActive
    }
}

impl ErrorFrame {
    /// `can_id` as sent: the class with [`can_id::ERR_FLAG`].
    pub fn can_id(&self) -> u32 {
        can_id::ERR_FLAG | self.class
    }

    fn with_counters(mut self, c: Counters) -> Self {
        self.class |= err::CNT;
        self.data[6] = c.tec;
        self.data[7] = c.rec;
        self
    }

    /// The controller entered `state` (`None` for [`CanState::Stopped`]).
    ///
    /// Warning and passive name the counter that got there, TX or RX (both if both did), as Linux's own drivers do;
    /// the driver takes its new state from them. Back to error active: [`err::CRTL_ACTIVE`]. Bus-off:
    /// [`err::BUSOFF`].
    pub fn state_change(state: CanState, c: Counters) -> Option<Self> {
        let mut e = Self::default();
        match state {
            CanState::Stopped => return None,
            CanState::BusOff => e.class = err::BUSOFF,
            CanState::ErrorActive => {
                e.class = err::CRTL;
                e.data[1] = err::CRTL_ACTIVE;
            }
            CanState::ErrorWarning | CanState::ErrorPassive => {
                let mut tx = counter_state(c.tec, false).min(state);
                let mut rx = counter_state(c.rec, c.rx_passive).min(state);
                if tx < state && rx < state {
                    // The counters disagree with the state the controller reports: name the higher one.
                    if c.tec >= c.rec {
                        tx = state;
                    } else {
                        rx = state;
                    }
                }
                let warning = state == CanState::ErrorWarning;
                e.class = err::CRTL;
                if tx == state {
                    e.data[1] |= if warning {
                        err::CRTL_TX_WARNING
                    } else {
                        err::CRTL_TX_PASSIVE
                    };
                }
                if rx == state {
                    e.data[1] |= if warning {
                        err::CRTL_RX_WARNING
                    } else {
                        err::CRTL_RX_PASSIVE
                    };
                }
            }
        }
        Some(e.with_counters(c))
    }

    /// The controller is back on the bus after bus-off (the driver sets error active).
    pub fn restarted() -> Self {
        Self {
            class: err::RESTARTED,
            ..Self::default()
        }
    }

    /// Protocol errors of both phases in one frame (the protocol has no field for the phase); `None` if there are
    /// none.
    ///
    /// ACK, bit 0 and bit 1 errors happen while sending, so they set [`err::PROT_TX`]. The location is the CRC
    /// sequence for a CRC error, else the ACK slot for an ACK error.
    pub fn bus_error(nominal: ProtocolErrors, data: ProtocolErrors, c: Counters) -> Option<Self> {
        if !nominal.any() && !data.any() {
            return None;
        }
        let p = ProtocolErrors {
            stuff: nominal.stuff || data.stuff,
            form: nominal.form || data.form,
            ack: nominal.ack || data.ack,
            bit0: nominal.bit0 || data.bit0,
            bit1: nominal.bit1 || data.bit1,
            crc: nominal.crc || data.crc,
        };
        let mut e = Self {
            class: err::PROT | err::BUSERROR,
            ..Self::default()
        };
        let flags = [
            (p.stuff, err::PROT_STUFF),
            (p.form, err::PROT_FORM),
            (p.bit0, err::PROT_BIT0),
            (p.bit1, err::PROT_BIT1),
            (p.ack || p.bit0 || p.bit1, err::PROT_TX),
        ];
        for (set, bit) in flags {
            if set {
                e.data[2] |= bit;
            }
        }
        if p.ack {
            e.class |= err::ACK;
        }
        e.data[3] = if p.crc {
            err::PROT_LOC_CRC_SEQ
        } else if p.ack {
            err::PROT_LOC_ACK
        } else {
            0
        };
        Some(e.with_counters(c))
    }

    /// A frame to send was dropped: sent just before its echo, which the driver needs to free the frame's slot (and
    /// then counts the frame as sent, a limit of the driver). [`err::TX_TIMEOUT`], with [`err::ACK`] when nobody
    /// acknowledged it. Bus-off isn't repeated here: the driver would count every such frame as another bus-off.
    pub fn dropped(reason: DropReason, c: Counters) -> Self {
        let class = match reason {
            DropReason::AckTimeout => err::TX_TIMEOUT | err::ACK,
            DropReason::BusOff | DropReason::Failed => err::TX_TIMEOUT,
        };
        Self {
            class,
            ..Self::default()
        }
        .with_counters(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- The host side, as `gs_usb.c` does it ----

    /// A frame as `gs_can_start_xmit` builds it: the buffer size depends on the mode, not on the frame.
    fn host_frame(echo_id: u32, can_id: u32, dlc: u8, flags: u8, data: &[u8], fd_mode: bool, quirk: bool) -> Vec<u8> {
        let size = HEADER_LEN + if fd_mode { FD_DATA_LEN } else { CLASSIC_DATA_LEN } + quirk as usize;
        let mut b = vec![0u8; size];
        b[0..4].copy_from_slice(&echo_id.to_le_bytes());
        b[4..8].copy_from_slice(&can_id.to_le_bytes());
        b[8] = dlc;
        b[9] = 1;
        b[10] = flags;
        b[HEADER_LEN..HEADER_LEN + data.len()].copy_from_slice(data);
        b
    }

    /// What `gs_usb_receive_bulk_callback` takes from a transfer, with hardware timestamps on: echo ID, can_id,
    /// DLC, flags, data, timestamp. Panics where the driver would drop the transfer as short.
    fn driver_reads(b: &[u8]) -> (u32, u32, u8, u8, Vec<u8>, u32) {
        assert!(b.len() >= HEADER_LEN);
        let (echo_id, can_id, dlc, flags) = (le32(b, 0), le32(b, 4), b[8], b[10]);
        let fd = flags & frame_flag::FD != 0;
        let min = if fd { 80 } else { 24 };
        assert!(b.len() >= min, "short read: {} < {}", b.len(), min);
        let len = if echo_id != ECHO_ID_RX {
            0
        } else if fd {
            fd_dlc_to_len(dlc).unwrap()
        } else if can_id & can_id::RTR_FLAG != 0 {
            0
        } else {
            (dlc as usize).min(8)
        };
        let ts = le32(b, if fd { 76 } else { 20 });
        (echo_id, can_id, dlc, flags, b[12..12 + len].to_vec(), ts)
    }

    // ---- Control requests ----

    #[test]
    fn requests() {
        for (b, r) in [
            (0, Request::HostFormat),
            (1, Request::BitTiming),
            (2, Request::Mode),
            (4, Request::BtConst),
            (5, Request::DeviceConfig),
            (6, Request::Timestamp),
            (7, Request::Identify),
            (10, Request::DataBitTiming),
            (11, Request::BtConstExt),
            (14, Request::GetState),
        ] {
            assert_eq!(Request::from_u8(b), Some(r));
            assert_eq!(r as u8, b);
        }
        // BERR, user ID, termination: not answered.
        for b in [3, 8, 9, 12, 13, 15, 32, 255] {
            assert_eq!(Request::from_u8(b), None);
        }
    }

    #[test]
    fn identify() {
        // As the driver sends it: `struct gs_identify_mode { __le32 mode; }`, GS_CAN_IDENTIFY_OFF 0, _ON 1.
        assert_eq!(parse_identify(&1u32.to_le_bytes()), Some(true));
        assert_eq!(parse_identify(&0u32.to_le_bytes()), Some(false));
        assert_eq!(parse_identify(&2u32.to_le_bytes()), None);
        assert_eq!(parse_identify(&[1, 0, 0]), None);
    }

    #[test]
    fn host_format() {
        assert!(host_format_is_le(&0x0000_BEEFu32.to_le_bytes()));
        assert!(!host_format_is_le(&0x0000_BEEFu32.to_be_bytes()));
        assert!(!host_format_is_le(&[0xEF, 0xBE, 0]));
    }

    #[test]
    fn device_config() {
        let r = device_config_reply(2, 2, 1);
        // icount = channels - 1, then sw and hw version.
        assert_eq!(r, [0, 0, 0, 1, 2, 0, 0, 0, 1, 0, 0, 0]);
    }

    #[test]
    fn bt_const_layout() {
        let nominal = TimingLimits {
            tseg1_min: 2,
            tseg1_max: 256,
            tseg2_min: 2,
            tseg2_max: 128,
            sjw_max: 128,
            brp_min: 1,
            brp_max: 512,
            brp_inc: 1,
        };
        let data = TimingLimits {
            tseg1_min: 1,
            tseg1_max: 32,
            tseg2_min: 2,
            tseg2_max: 16,
            sjw_max: 16,
            brp_min: 1,
            brp_max: 32,
            brp_inc: 1,
        };
        let f = feature::FD | feature::BT_CONST_EXT | feature::REQ_USB_QUIRK_LPC546XX;
        let r = bt_const_reply(f, 60_000_000, &nominal);
        let words: Vec<u32> = (0..10).map(|i| le32(&r, 4 * i)).collect();
        assert_eq!(words, [f, 60_000_000, 2, 256, 2, 128, 128, 1, 512, 1]);

        let r = bt_const_ext_reply(f, 60_000_000, &nominal, &data);
        assert_eq!(&r[..BT_CONST_LEN], &bt_const_reply(f, 60_000_000, &nominal));
        let words: Vec<u32> = (10..18).map(|i| le32(&r, 4 * i)).collect();
        assert_eq!(words, [1, 32, 2, 16, 16, 1, 32, 1]);
    }

    #[test]
    fn bit_timing() {
        let mut p = Vec::new();
        for v in [3u32, 8, 4, 2, 6] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        let t = parse_bit_timing(&p).unwrap();
        assert_eq!(
            t,
            BitTiming {
                prop_seg: 3,
                phase_seg1: 8,
                phase_seg2: 4,
                sjw: 2,
                brp: 6
            }
        );
        assert_eq!(t.tseg1(), Some(11));
        assert_eq!(parse_bit_timing(&p[..19]), None);
        let big = BitTiming {
            prop_seg: u32::MAX,
            phase_seg1: 1,
            ..t
        };
        assert_eq!(big.tseg1(), None);
    }

    #[test]
    fn mode() {
        let p = |mode: u32, flags: u32| {
            let mut v = mode.to_le_bytes().to_vec();
            v.extend_from_slice(&flags.to_le_bytes());
            v
        };
        assert_eq!(parse_mode(&p(0, 0)), Some(Mode::Reset));
        // What the driver sends for `fd on loopback on listen-only on one-shot on berr-reporting on`, with the
        // timestamps it always asks for.
        let all = mode_flag::LOOP_BACK
            | mode_flag::LISTEN_ONLY
            | mode_flag::ONE_SHOT
            | mode_flag::BERR_REPORTING
            | mode_flag::FD
            | mode_flag::HW_TIMESTAMP;
        let Some(Mode::Start(f)) = parse_mode(&p(1, all)) else {
            panic!()
        };
        assert!(f.loopback() && f.listen_only() && f.one_shot() && f.berr_reporting() && f.fd() && f.hw_timestamp());
        assert_eq!(f.unsupported(all), 0);
        let Some(Mode::Start(f)) = parse_mode(&p(1, mode_flag::TRIPLE_SAMPLE | mode_flag::FD)) else {
            panic!()
        };
        assert!(!f.loopback() && !f.listen_only() && !f.one_shot() && f.fd());
        assert_eq!(f.unsupported(all), mode_flag::TRIPLE_SAMPLE);
        assert_eq!(parse_mode(&p(2, 0)), None);
        assert_eq!(parse_mode(&p(1, 0)[..7]), None);
    }

    #[test]
    fn state() {
        let r = state_reply(CanState::ErrorPassive, 130, 5);
        assert_eq!(le32(&r, 0), 2);
        assert_eq!(le32(&r, 4), 5, "REC first");
        assert_eq!(le32(&r, 8), 130);
        assert_eq!(le32(&state_reply(CanState::Stopped, 0, 0), 0), 4);
    }

    // ---- Frames from the host ----

    #[test]
    fn host_frames_every_size() {
        let data = [1, 2, 3, 4, 5, 6, 7, 8];
        let id = 0x123;
        // Classic frames: 20 bytes, 21 with the quirk byte, 76/77 in CAN FD mode.
        for (fd_mode, quirk) in [(false, false), (false, true), (true, false), (true, true)] {
            let b = host_frame(7, id, 8, 0, &data, fd_mode, quirk);
            let f = parse_host_frame(&b).unwrap();
            assert_eq!(
                (f.echo_id, f.id(), f.dlc, f.channel, f.data),
                (7, 0x123, 8, 1, &data[..])
            );
            assert!(!f.fd() && !f.extended() && !f.remote() && !f.error());
        }
        // CAN FD, 64 bytes, BRS and ESI, extended ID.
        let data: Vec<u8> = (0..64).collect();
        let can_id = 0x1ABC_DEF0 | can_id::EFF_FLAG;
        let flags = frame_flag::FD | frame_flag::BRS | frame_flag::ESI;
        for quirk in [false, true] {
            let b = host_frame(9, can_id, 15, flags, &data, true, quirk);
            let f = parse_host_frame(&b).unwrap();
            assert_eq!((f.echo_id, f.id(), f.data), (9, 0x1ABC_DEF0, &data[..]));
            assert!(f.fd() && f.brs() && f.esi() && f.extended());
        }
    }

    #[test]
    fn host_frame_lengths() {
        // FD DLC 9 = 12 bytes.
        let b = host_frame(0, 0x10, 9, frame_flag::FD, &[0xAA; 12], true, false);
        assert_eq!(parse_host_frame(&b).unwrap().data, &[0xAA; 12]);
        // A classic DLC above 8 (len8_dlc) carries 8 bytes, and the raw DLC is kept.
        let b = host_frame(0, 0x10, 12, 0, &[0x55; 8], false, false);
        let f = parse_host_frame(&b).unwrap();
        assert_eq!((f.dlc, f.data.len()), (12, 8));
        // A remote frame has no data, whatever its DLC.
        let b = host_frame(0, 0x10 | can_id::RTR_FLAG, 4, 0, &[], false, false);
        let f = parse_host_frame(&b).unwrap();
        assert!(f.remote());
        assert_eq!((f.dlc, f.data.len()), (4, 0));
        // Only the data the DLC covers must be there.
        let b = host_frame(0, 0x10, 2, 0, &[1, 2], false, false);
        assert_eq!(parse_host_frame(&b[..14]).unwrap().data, &[1, 2]);
    }

    #[test]
    fn host_frame_errors() {
        let b = host_frame(0, 0x10, 8, 0, &[0; 8], false, false);
        assert_eq!(parse_host_frame(&b[..11]), Err(FrameError::Short));
        assert_eq!(parse_host_frame(&b[..19]), Err(FrameError::Short));
        let b = host_frame(0, 0x10, 15, frame_flag::FD, &[], false, false);
        assert_eq!(
            parse_host_frame(&b),
            Err(FrameError::Short),
            "an FD frame in a classic-size buffer"
        );
        let b = host_frame(0, 0x10, 16, frame_flag::FD, &[], true, false);
        assert_eq!(parse_host_frame(&b), Err(FrameError::BadDlc));
        let b = host_frame(ECHO_ID_RX, 0x10, 0, 0, &[], false, false);
        assert_eq!(parse_host_frame(&b), Err(FrameError::BadEchoId));
        let b = host_frame(0, 0x10 | can_id::ERR_FLAG, 8, 0, &[0; 8], false, false);
        assert!(parse_host_frame(&b).unwrap().error());
    }

    // ---- Frames to the host ----

    #[test]
    fn received_frames_as_the_driver_reads_them() {
        let mut out = [0xEEu8; MAX_IN_LEN];
        // Classic, standard ID, 3 bytes: 24 bytes with the timestamp at 20; the rest of the data area is zero.
        let h = Header {
            echo_id: ECHO_ID_RX,
            can_id: make_can_id(0x7A5, false, false),
            dlc: 3,
            channel: 1,
            flags: 0,
        };
        let n = write_frame(&mut out, &h, &[1, 2, 3], Some(0x1234_5678));
        assert_eq!(n, 24);
        assert_eq!(
            driver_reads(&out[..n]),
            (ECHO_ID_RX, 0x7A5, 3, 0, vec![1, 2, 3], 0x1234_5678)
        );
        assert_eq!(&out[15..20], &[0; 5]);
        assert_eq!(out[9], 1);
        // CAN FD, extended ID, BRS, 48 bytes: 80 bytes with the timestamp at 76.
        let data: Vec<u8> = (100..148).collect();
        let h = Header {
            echo_id: ECHO_ID_RX,
            can_id: make_can_id(0x1234_5678, true, false),
            dlc: 14,
            channel: 0,
            flags: frame_flag::FD | frame_flag::BRS,
        };
        let n = write_frame(&mut out, &h, &data, Some(42));
        assert_eq!(n, 80);
        let (_, can_id, dlc, flags, d, ts) = driver_reads(&out[..n]);
        assert_eq!(
            (can_id, dlc, flags, d, ts),
            (0x9234_5678, 14, frame_flag::FD | frame_flag::BRS, data, 42)
        );
        assert_eq!(&out[60..76], &[0; 16]);
        // A remote frame.
        assert_eq!(make_can_id(0x7FF, false, true), 0x4000_07FF);
        // Without timestamps: header and data area.
        assert_eq!(in_frame_len(false, false), 20);
        assert_eq!(in_frame_len(true, false), 76);
    }

    #[test]
    fn echoes() {
        let mut out = [0xEEu8; MAX_IN_LEN];
        let n = write_echo(&mut out, 3, 1, false, None, Some(1000));
        assert_eq!(n, 24);
        assert_eq!(driver_reads(&out[..n]), (3, 0, 0, 0, vec![], 1000));
        assert_eq!(&out[12..20], &[0; 8]);
        // A CAN FD frame's echo is CAN FD too: the driver reads its timestamp at 76.
        let n = write_echo(&mut out, 9, 0, true, None, Some(2000));
        assert_eq!(n, 80);
        assert_eq!(driver_reads(&out[..n]), (9, 0, 0, frame_flag::FD, vec![], 2000));
        assert_eq!(out[12..76], [0; 64]);
    }

    #[test]
    fn echoes_carry_the_sent_frame() {
        let mut store = EchoStore::<4>::new();
        let mut out = [0xEEu8; MAX_IN_LEN];
        // Classic, extended ID (the driver reads the header and timestamp; host software reads the data too).
        let b = host_frame(2, 0x8000_0123, 3, 0, &[1, 2, 3], false, true);
        assert!(store.insert(&parse_host_frame(&b).unwrap()));
        let n = store.take(2, |f| write_echo(&mut out, 2, 1, false, f, Some(7)));
        assert_eq!(n, 24);
        assert_eq!(driver_reads(&out[..n]), (2, 0x8000_0123, 3, 0, vec![], 7));
        assert_eq!(out[9], 1);
        assert_eq!(out[12..20], [1, 2, 3, 0, 0, 0, 0, 0]);
        // Taken: a second echo under the same ID finds nothing.
        let n = store.take(2, |f| write_echo(&mut out, 2, 1, false, f, Some(8)));
        assert_eq!(driver_reads(&out[..n]), (2, 0, 0, 0, vec![], 8));
        assert_eq!(out[12..20], [0; 8]);
        // CAN FD with BRS, 12 bytes (DLC 9).
        let data: Vec<u8> = (0..12).collect();
        let b = host_frame(5, 0x7FF, 9, frame_flag::FD | frame_flag::BRS, &data, true, true);
        store.insert(&parse_host_frame(&b).unwrap());
        let n = store.take(5, |f| write_echo(&mut out, 5, 0, true, f, Some(9)));
        assert_eq!(n, 80);
        assert_eq!(
            driver_reads(&out[..n]),
            (5, 0x7FF, 9, frame_flag::FD | frame_flag::BRS, vec![], 9)
        );
        assert_eq!(out[12..24], data[..]);
        assert_eq!(out[24..76], [0; 52]);
    }

    #[test]
    fn echo_store_same_id_oldest_first_and_full() {
        let mut store = EchoStore::<2>::new();
        let mut ids = Vec::new();
        for id in [0x10, 0x11, 0x12] {
            let b = host_frame(0, id, 0, 0, &[], false, false);
            ids.push(store.insert(&parse_host_frame(&b).unwrap()));
        }
        // The third doesn't fit.
        assert_eq!(ids, [true, true, false]);
        let can_id = |store: &mut EchoStore<2>| store.take(0, |f| f.map(|f| f.can_id));
        assert_eq!(can_id(&mut store), Some(0x10));
        // A freed slot is reused, and the newer frame comes after the older one.
        let b = host_frame(0, 0x13, 0, 0, &[], false, false);
        assert!(store.insert(&parse_host_frame(&b).unwrap()));
        assert_eq!(can_id(&mut store), Some(0x11));
        assert_eq!(can_id(&mut store), Some(0x13));
        assert_eq!(can_id(&mut store), None);
        // Cleared: nothing left.
        let b = host_frame(4, 0x14, 0, 0, &[], false, false);
        store.insert(&parse_host_frame(&b).unwrap());
        store.clear();
        assert_eq!(store.take(4, |f| f.is_some()), false);
    }

    #[test]
    fn error_frames_are_classic_received_frames() {
        let mut out = [0u8; MAX_IN_LEN];
        let e = ErrorFrame::restarted();
        let n = write_error(&mut out, 1, &e, frame_flag::OVERFLOW | frame_flag::FD, Some(5));
        assert_eq!(n, 24);
        let (echo_id, can_id, dlc, flags, data, ts) = driver_reads(&out[..n]);
        assert_eq!(echo_id, ECHO_ID_RX);
        assert_eq!(can_id, can_id::ERR_FLAG | err::RESTARTED);
        assert_eq!((dlc, flags, data, ts), (8, frame_flag::OVERFLOW, vec![0; 8], 5));
    }

    // ---- Error frames ----

    fn counters(tec: u8, rec: u8) -> Counters {
        Counters {
            tec,
            rec,
            rx_passive: false,
        }
    }

    #[test]
    fn state_changes() {
        use CanState::*;
        // TX warning, with the counters.
        let e = ErrorFrame::state_change(ErrorWarning, counters(96, 0)).unwrap();
        assert_eq!(e.class, err::CRTL | err::CNT);
        assert_eq!(e.data, [0, err::CRTL_TX_WARNING, 0, 0, 0, 0, 96, 0]);
        // RX passive: the receiver's passive flag counts even below 128.
        let c = Counters {
            tec: 0,
            rec: 127,
            rx_passive: true,
        };
        let e = ErrorFrame::state_change(ErrorPassive, c).unwrap();
        assert_eq!(e.data[1], err::CRTL_RX_PASSIVE);
        // TX passive while RX is only at warning: only TX is named.
        let e = ErrorFrame::state_change(ErrorPassive, counters(128, 100)).unwrap();
        assert_eq!(e.data[1], err::CRTL_TX_PASSIVE);
        // Both at warning.
        let e = ErrorFrame::state_change(ErrorWarning, counters(100, 100)).unwrap();
        assert_eq!(e.data[1], err::CRTL_TX_WARNING | err::CRTL_RX_WARNING);
        // The controller says warning, the counters don't reach it: the higher one is named.
        let e = ErrorFrame::state_change(ErrorWarning, counters(90, 95)).unwrap();
        assert_eq!(e.data[1], err::CRTL_RX_WARNING);
        // Back to active.
        let e = ErrorFrame::state_change(ErrorActive, counters(95, 0)).unwrap();
        assert_eq!((e.class, e.data[1]), (err::CRTL | err::CNT, err::CRTL_ACTIVE));
        // Bus-off.
        let e = ErrorFrame::state_change(BusOff, counters(255, 0)).unwrap();
        assert_eq!(e.class, err::BUSOFF | err::CNT);
        assert_eq!(e.data[1], 0);
        assert_eq!(ErrorFrame::state_change(Stopped, counters(0, 0)), None);
    }

    #[test]
    fn bus_errors() {
        let none = ProtocolErrors::default();
        assert_eq!(ErrorFrame::bus_error(none, none, counters(0, 0)), None);
        // An ACK error in the nominal phase: sent by us, located at the ACK slot.
        let ack = ProtocolErrors { ack: true, ..none };
        let e = ErrorFrame::bus_error(ack, none, counters(8, 0)).unwrap();
        assert_eq!(e.class, err::PROT | err::BUSERROR | err::ACK | err::CNT);
        assert_eq!(e.data, [0, 0, err::PROT_TX, err::PROT_LOC_ACK, 0, 0, 8, 0]);
        // Stuff in the nominal phase, CRC in the data phase: one frame for both.
        let stuff = ProtocolErrors { stuff: true, ..none };
        let crc = ProtocolErrors { crc: true, ..none };
        let e = ErrorFrame::bus_error(stuff, crc, counters(0, 9)).unwrap();
        assert_eq!(e.class, err::PROT | err::BUSERROR | err::CNT);
        assert_eq!(e.data, [0, 0, err::PROT_STUFF, err::PROT_LOC_CRC_SEQ, 0, 0, 0, 9]);
        // Form, bit 0, bit 1.
        let p = ProtocolErrors {
            form: true,
            bit0: true,
            bit1: true,
            ..none
        };
        let e = ErrorFrame::bus_error(none, p, counters(0, 0)).unwrap();
        assert_eq!(
            e.data[2],
            err::PROT_FORM | err::PROT_BIT0 | err::PROT_BIT1 | err::PROT_TX
        );
        assert_eq!(e.data[3], 0);
    }

    #[test]
    fn dropped_frames() {
        let e = ErrorFrame::dropped(DropReason::AckTimeout, counters(128, 0));
        assert_eq!(e.class, err::TX_TIMEOUT | err::ACK | err::CNT);
        assert_eq!(e.data, [0, 0, 0, 0, 0, 0, 128, 0]);
        // Never BUSOFF again: the driver would count another bus-off.
        let e = ErrorFrame::dropped(DropReason::BusOff, counters(0, 0));
        assert_eq!(e.class, err::TX_TIMEOUT | err::CNT);
        let e = ErrorFrame::dropped(DropReason::Failed, counters(0, 0));
        assert_eq!(e.class, err::TX_TIMEOUT | err::CNT);
    }

    #[test]
    fn restarted() {
        let e = ErrorFrame::restarted();
        assert_eq!((e.can_id(), e.data), (can_id::ERR_FLAG | err::RESTARTED, [0; 8]));
    }
}

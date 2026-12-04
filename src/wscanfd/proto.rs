//! The `wscanfd` protocol's framing and command payloads, with no hardware access.
//!
//! Host tests, without the embedded dependencies:
//! `rustc --edition 2024 --test src/wscanfd/proto.rs -o target/proto-test && target/proto-test`
//!
//! A packet, on the command endpoints (0x01 OUT, 0x81 IN), all fields big-endian:
//!
//! ```text
//! 0xBEEF | len: u16 | pkgall: u8 = 1 | pkgcur: u8 = 1 | cmd: u16 | payload[len] | check: u16 | 0xDEAD
//! check = pkgcur * 256 + pkgall * 256 + len + 2 * cmd + (sum of the payload's u16 words) + 0xBEAD, mod 2^16
//! ```
//!
//! An odd trailing payload byte isn't part of the sum. A reply is a packet with the request's `cmd`.

/// First two bytes of every packet.
pub const HEAD: u16 = 0xBEEF;
/// Last two bytes of every packet.
pub const TAIL: u16 = 0xDEAD;
/// Added to every checksum.
const CHECK_BIAS: u16 = 0xBEAD;
/// Bytes before the payload.
pub const HEADER_LEN: usize = 8;
/// Bytes around the payload: header, checksum and tail.
pub const OVERHEAD: usize = HEADER_LEN + 4;
/// Largest payload.
pub const MAX_PAYLOAD: usize = 500;
/// Largest packet.
pub const MAX_PACKET: usize = MAX_PAYLOAD + OVERHEAD;

/// Command codes.
pub mod cmd {
    /// Open handshake: a 32-byte challenge; any 32-byte reply is accepted.
    pub const OPEN: u16 = 0x8001;
    /// Configure a channel (bit timing, mode); it stays off the bus until started.
    pub const INIT_CAN: u16 = 0x8002;
    /// Put a configured channel on the bus.
    pub const START_CAN: u16 = 0x8003;
    /// A frame to send. No reply.
    pub const TRANSMIT: u16 = 0x8004;
    /// Device info: no payload; the reply carries the versions and the serial number.
    pub const DEVICE_INFO: u16 = 0x8005;
    /// Take a channel off the bus; frames not sent yet are dropped.
    pub const RESET_CAN: u16 = 0x8009;
    /// Close: the host is done with the device.
    pub const CLOSE: u16 = 0x800A;
    /// Acceptance filter (only "accept all" is supported).
    pub const FILTER: u16 = 0x800B;
    /// Drop the frames a channel hasn't sent yet; it stays on the bus.
    pub const CLEAR_BUFFER: u16 = 0x800C;
    /// Channel status: counters and the controller's protocol status.
    pub const GET_STATUS: u16 = 0x800D;
    /// Both channels' configuration, as InitCAN set it.
    pub const GET_PARA: u16 = 0x800E;
}

/// Why a packet was refused.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(not(test), derive(defmt::Format))]
pub enum ParseError {
    /// Fewer bytes than the header says.
    Short,
    /// Doesn't start with `HEAD`.
    Head,
    /// Payload longer than `MAX_PAYLOAD`.
    Length,
    /// Doesn't end with `TAIL`.
    Tail,
    /// Checksum mismatch.
    Checksum,
    /// `pkgall`/`pkgcur` other than 1/1 (a command split over several packets, which this firmware doesn't take).
    Split,
}

/// A packet parsed from a buffer.
#[derive(Debug, Eq, PartialEq)]
pub struct Packet<'a> {
    /// Command code.
    pub cmd: u16,
    /// Payload.
    pub payload: &'a [u8],
}

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

/// The checksum of a packet with `pkgall` = `pkgcur` = 1.
pub fn checksum(cmd: u16, payload: &[u8]) -> u16 {
    checksum_parts(1, 1, cmd, payload)
}

fn checksum_parts(pkgall: u8, pkgcur: u8, cmd: u16, payload: &[u8]) -> u16 {
    let mut c = (pkgcur as u16 * 256)
        .wrapping_add(pkgall as u16 * 256)
        .wrapping_add(payload.len() as u16)
        .wrapping_add(cmd.wrapping_mul(2));
    for w in payload.as_chunks::<2>().0 {
        c = c.wrapping_add(u16::from_be_bytes(*w));
    }
    c.wrapping_add(CHECK_BIAS)
}

/// Parses the packet at the start of `buf`. Returns it and the number of bytes it took, so a transfer holding several
/// packets can be walked.
pub fn parse(buf: &[u8]) -> Result<(Packet<'_>, usize), ParseError> {
    if buf.len() < OVERHEAD {
        return Err(ParseError::Short);
    }
    if be16(buf, 0) != HEAD {
        return Err(ParseError::Head);
    }
    let len = be16(buf, 2) as usize;
    if len > MAX_PAYLOAD {
        return Err(ParseError::Length);
    }
    let total = len + OVERHEAD;
    if buf.len() < total {
        return Err(ParseError::Short);
    }
    if be16(buf, HEADER_LEN + len + 2) != TAIL {
        return Err(ParseError::Tail);
    }
    let (pkgall, pkgcur, cmd) = (buf[4], buf[5], be16(buf, 6));
    let payload = &buf[HEADER_LEN..HEADER_LEN + len];
    if be16(buf, HEADER_LEN + len) != checksum_parts(pkgall, pkgcur, cmd, payload) {
        return Err(ParseError::Checksum);
    }
    if (pkgall, pkgcur) != (1, 1) {
        return Err(ParseError::Split);
    }
    Ok((Packet { cmd, payload }, total))
}

/// Frames a packet in `buf` around the `len`-byte payload already at `buf[HEADER_LEN..]`. Returns the packet's
/// length.
///
/// Panics if `len > MAX_PAYLOAD` or `buf` is shorter than the packet.
pub fn frame_in_place(buf: &mut [u8], cmd: u16, len: usize) -> usize {
    assert!(len <= MAX_PAYLOAD && buf.len() >= len + OVERHEAD);
    buf[0..2].copy_from_slice(&HEAD.to_be_bytes());
    buf[2..4].copy_from_slice(&(len as u16).to_be_bytes());
    buf[4] = 1;
    buf[5] = 1;
    buf[6..8].copy_from_slice(&cmd.to_be_bytes());
    let check = checksum(cmd, &buf[HEADER_LEN..HEADER_LEN + len]);
    buf[HEADER_LEN + len..HEADER_LEN + len + 2].copy_from_slice(&check.to_be_bytes());
    buf[HEADER_LEN + len + 2..HEADER_LEN + len + 4].copy_from_slice(&TAIL.to_be_bytes());
    len + OVERHEAD
}

/// Length of the open handshake's challenge and reply.
pub const OPEN_LEN: usize = 32;

/// The open handshake's reply: the challenge itself (hosts accept any 32 bytes), cut or zero-padded to 32 bytes.
pub fn open_reply(challenge: &[u8], out: &mut [u8; OPEN_LEN]) {
    let n = challenge.len().min(OPEN_LEN);
    out.fill(0);
    out[..n].copy_from_slice(&challenge[..n]);
}

/// Length of the serial number in the device info reply.
pub const SERIAL_LEN: usize = 20;
/// Length of the device info reply.
pub const DEVICE_INFO_LEN: usize = 76;

/// What the device info reply reports.
pub struct DeviceInfo {
    /// Hardware version, BCD-like: `0x0200` is V2.00.
    pub hw_version: u16,
    /// Firmware version, same format. `wscanfd` turns on echo mode from `0x0213`.
    pub fw_version: u16,
    /// Number of CAN channels.
    pub channels: u8,
    /// Serial number, ASCII, zero-padded.
    pub serial: [u8; SERIAL_LEN],
}

/// The device info reply's payload:
///
/// | Bytes | Content |
/// |---|---|
/// | 0..2 | hardware version, BE16 |
/// | 2..4 | firmware version, BE16 |
/// | 4..7 | zero |
/// | 7 | number of CAN channels |
/// | 8..28 | serial number, ASCII, zero-padded |
/// | 28..76 | zero |
pub fn device_info_reply(info: &DeviceInfo, out: &mut [u8; DEVICE_INFO_LEN]) {
    out.fill(0);
    out[0..2].copy_from_slice(&info.hw_version.to_be_bytes());
    out[2..4].copy_from_slice(&info.fw_version.to_be_bytes());
    out[7] = info.channels;
    out[8..8 + SERIAL_LEN].copy_from_slice(&info.serial);
}

/// The close reply's payload.
pub const CLOSE_REPLY: [u8; 2] = [0, 0];

/// Reply payload of InitCAN and StartCAN.
pub const EMPTY_REPLY: [u8; 0] = [];
/// Reply payload of ResetCAN and ClearBuffer.
pub const OK_REPLY: [u8; 2] = [0, 0];
/// Reply payload of the filter command.
pub const FILTER_REPLY: [u8; 2] = [0x7F, 0];

/// Bit timing as InitCAN gives it: a big-endian word `(brp - 1) << 24 | (sjw - 1) << 16 | (tseg1 - 1) << 8 |
/// (tseg2 - 1)`, for a 60 MHz CAN clock. The fields here are the real values (not minus one).
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(not(test), derive(defmt::Format))]
pub struct Timing {
    /// Prescaler, 1..=256.
    pub brp: u16,
    /// Synchronization jump width in time quanta, 1..=256.
    pub sjw: u16,
    /// Time segment 1 (propagation + phase 1) in time quanta, 1..=256.
    pub tseg1: u16,
    /// Time segment 2 in time quanta, 1..=256.
    pub tseg2: u16,
}

impl Timing {
    /// Decodes a timing word.
    pub fn from_word(w: u32) -> Self {
        let f = |shift: u32| ((w >> shift) & 0xFF) as u16 + 1;
        Self {
            brp: f(24),
            sjw: f(16),
            tseg1: f(8),
            tseg2: f(0),
        }
    }
}

/// What InitCAN asks for.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(not(test), derive(defmt::Format))]
pub struct Init {
    /// Channel, 0 or 1.
    pub channel: u8,
    /// CAN FD (the data timing applies); otherwise classic CAN only.
    pub fd: bool,
    /// Listen only: receive, but never send anything (no ACKs either).
    pub listen_only: bool,
    /// Nominal (arbitration) bit timing.
    pub nominal: Timing,
    /// Data phase bit timing (CAN FD with bit rate switching).
    pub data: Timing,
    /// CAN FD frames in Bosch's original (non-ISO) format.
    pub non_iso: bool,
    /// The mode byte, when it's neither normal (0) nor listen-only (1): taken as normal.
    pub unknown_mode: Option<u8>,
}

/// InitCAN's payload:
///
/// | Bytes | Content |
/// |---|---|
/// | 0..2 | `55 02` |
/// | 2 | channel |
/// | 3 | 1 = CAN FD controller |
/// | 4 | mode: 0 normal, 1 listen only |
/// | 18..22 | nominal timing word, BE32 |
/// | 22..26 | data timing word, BE32 |
/// | 30 | flags: `0x80` non-ISO CAN FD |
///
/// The other bytes (acceptance code and mask, filter mode, termination request) aren't used.
pub fn parse_init(p: &[u8]) -> Option<Init> {
    if p.len() < 31 {
        return None;
    }
    let word = |at: usize| u32::from_be_bytes([p[at], p[at + 1], p[at + 2], p[at + 3]]);
    Some(Init {
        channel: p[2],
        fd: p[3] != 0,
        listen_only: p[4] == 1,
        nominal: Timing::from_word(word(18)),
        data: Timing::from_word(word(22)),
        non_iso: p[30] & 0x80 != 0,
        unknown_mode: (p[4] > 1).then_some(p[4]),
    })
}

/// The channel byte of StartCAN (`55 80 03 ch`).
pub fn start_channel(p: &[u8]) -> Option<u8> {
    p.get(3).copied()
}

/// The channel byte of ResetCAN, ClearBuffer and GetStatus (`55 xx 29 dev ch 00 00 00`).
pub fn channel_at_4(p: &[u8]) -> Option<u8> {
    p.get(4).copied()
}

/// The filter command: `Some(channel)` for "accept all" (`7E ch ..`), `None` for anything else (ID ranges).
pub fn filter_accept_all(p: &[u8]) -> Option<u8> {
    match p {
        [0x7E, ch, ..] => Some(*ch),
        _ => None,
    }
}

/// A frame to send, from Transmit.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct Transmit {
    /// Channel, 0 or 1.
    pub channel: u8,
    /// Identifier: 11 or 29 bits.
    pub id: u32,
    /// 29-bit identifier.
    pub extended: bool,
    /// Remote frame (classic only).
    pub rtr: bool,
    /// CAN FD frame.
    pub fd: bool,
    /// Bit rate switching (CAN FD only).
    pub brs: bool,
    /// Classic: the DLC, 0..=8 (also for remote frames); CAN FD: the data length, 0..=64.
    pub len: u8,
    /// Data; bytes past `len` are zero.
    pub data: [u8; 64],
    /// Send an echo once the frame is on the bus and ACKed (`transmit_type` 2 or 3).
    pub echo: bool,
}

/// Transmit's payload, classic (26 bytes) or CAN FD (86 bytes):
///
/// | Classic | CAN FD | Content |
/// |---|---|---|
/// | 0..2 `55 F1` | 0..2 `55 F2` | marker |
/// | 4 | 4 | 1 = extended identifier |
/// | 5 | – | 1 = remote frame |
/// | 6..10 | 6..10 | identifier, BE32 |
/// | 10 | 10 | classic: DLC; CAN FD: data length |
/// | 11..19 | 14..78 | data |
/// | – | 11 | bit 0: bit rate switching |
/// | 20 | 13 | channel |
/// | 21 | 81 | `transmit_type`: bit 1 = echo |
pub fn parse_transmit(p: &[u8]) -> Option<Transmit> {
    let (fd, len, data_at, ch_at, type_at) = match p {
        [0x55, 0xF1, ..] if p.len() >= 22 => (false, p[10].min(8), 11, 20, 21),
        [0x55, 0xF2, ..] if p.len() >= 82 => (true, p[10].min(64), 14, 13, 81),
        _ => return None,
    };
    let extended = p[4] != 0;
    let id = u32::from_be_bytes([p[6], p[7], p[8], p[9]]) & if extended { 0x1FFF_FFFF } else { 0x7FF };
    let rtr = !fd && p[5] != 0;
    let mut data = [0u8; 64];
    if !rtr {
        data[..len as usize].copy_from_slice(&p[data_at..data_at + len as usize]);
    }
    Some(Transmit {
        channel: p[ch_at],
        id,
        extended,
        rtr,
        fd,
        brs: fd && p[11] & 1 != 0,
        len,
        data,
        echo: p[type_at] & 2 != 0,
    })
}

/// Length of a classic frame's record.
pub const RECORD_CLASSIC_LEN: usize = 21;
/// Length of a CAN FD frame's record.
pub const RECORD_FD_LEN: usize = 76;
/// Largest IN transfer on 0x82/0x83: whole records, never a multiple of 512 (so never a zero-length packet).
pub const MAX_RECORDS_LEN: usize = 511;

/// A frame for a record on 0x82/0x83: received, or the echo of a sent one.
pub struct RecordFrame<'a> {
    /// Identifier: 11 or 29 bits.
    pub id: u32,
    /// 29-bit identifier.
    pub extended: bool,
    /// Remote frame.
    pub rtr: bool,
    /// CAN FD frame.
    pub fd: bool,
    /// Bit rate switching.
    pub brs: bool,
    /// Error state indicator.
    pub esi: bool,
    /// DLC, 0..=15.
    pub dlc: u8,
    /// Data (at most 8 bytes classic, 64 CAN FD; longer is cut).
    pub data: &'a [u8],
}

/// Record length for a classic (`fd` = false) or CAN FD frame.
pub fn record_len(fd: bool) -> usize {
    if fd { RECORD_FD_LEN } else { RECORD_CLASSIC_LEN }
}

/// Writes a frame's record to the start of `out` and returns its length. `echo`: the echo of a sent frame (ANMF =
/// 0), otherwise a received one (ANMF = 1, filter index 127). `ts`: timestamp in 100 us ticks.
///
/// Classic, 21 bytes: `R0 LE32 | R1 LE32 | data[8] | 0x55 | ts LE32`. CAN FD, 76 bytes: `R0 LE32 | R1 LE32 |
/// data[64] | ts LE32`. R0 and R1 follow the M_CAN's RX element: R0 = identifier (a standard one in bits 28:18),
/// RTR bit 29, XTD bit 30, ESI bit 31; R1 = DLC bits 19:16, BRS bit 20, FDF bit 21, filter index bits 30:24, ANMF
/// bit 31.
///
/// Panics if `out` is shorter than the record.
pub fn write_record(f: &RecordFrame<'_>, echo: bool, ts: u32, out: &mut [u8]) -> usize {
    let mut r0 = if f.extended {
        (f.id & 0x1FFF_FFFF) | 1 << 30
    } else {
        (f.id & 0x7FF) << 18
    };
    if f.rtr {
        r0 |= 1 << 29;
    }
    if f.esi {
        r0 |= 1 << 31;
    }
    let mut r1 = ((f.dlc & 0xF) as u32) << 16;
    if f.brs {
        r1 |= 1 << 20;
    }
    if f.fd {
        r1 |= 1 << 21;
    }
    if !echo {
        r1 |= 1 << 31 | 127 << 24;
    }
    let len = record_len(f.fd);
    let out = &mut out[..len];
    out.fill(0);
    out[0..4].copy_from_slice(&r0.to_le_bytes());
    out[4..8].copy_from_slice(&r1.to_le_bytes());
    let room = if f.fd { 64 } else { 8 };
    let n = if f.rtr { 0 } else { f.data.len().min(room) };
    out[8..8 + n].copy_from_slice(&f.data[..n]);
    if f.fd {
        out[72..76].copy_from_slice(&ts.to_le_bytes());
    } else {
        out[16] = 0x55;
        out[17..21].copy_from_slice(&ts.to_le_bytes());
    }
    len
}

/// Length of the GetStatus reply.
pub const STATUS_LEN: usize = 64;

/// The GetStatus reply's payload: byte 0 = channel, 2..4 = frames received (LE16), 10..12 = the controller's protocol
/// status register (LE16), 14..16 = frames sent and ACKed (LE16), 22..24 = the protocol status again; zeros
/// elsewhere. A channel that isn't configured reports only its number.
pub fn status_reply(channel: u8, rx: u32, tx: u32, psr: u32, out: &mut [u8; STATUS_LEN]) {
    out.fill(0);
    out[0] = channel;
    out[2..4].copy_from_slice(&(rx as u16).to_le_bytes());
    out[10..12].copy_from_slice(&(psr as u16).to_le_bytes());
    out[14..16].copy_from_slice(&(tx as u16).to_le_bytes());
    out[22..24].copy_from_slice(&(psr as u16).to_le_bytes());
}

/// Length of the GetPara reply.
pub const PARA_LEN: usize = 64;

/// A configured channel, for GetPara.
pub struct ParaChannel {
    /// Listen only (mode 1), otherwise normal (mode 0).
    pub listen_only: bool,
    /// Nominal bit timing.
    pub nominal: Timing,
    /// Data phase bit timing; `None` for classic CAN (reported as zeros).
    pub data: Option<Timing>,
}

/// The GetPara reply's payload: `00 01`, then a 13-byte record per channel (channel 0 at 2, channel 1 at 15), zeros
/// after. A record: configured (1), mode, 0, nominal prescaler - 1 (LE16), SJW - 1, TSEG1 - 1, TSEG2 - 1, data
/// prescaler - 1 (LE16), SJW - 1, TSEG1 - 1, TSEG2 - 1. A channel that isn't configured is all zeros.
pub fn para_reply(channels: &[Option<ParaChannel>; 2], out: &mut [u8; PARA_LEN]) {
    out.fill(0);
    out[1] = 1;
    for (i, ch) in channels.iter().enumerate() {
        let Some(c) = ch else { continue };
        let rec = &mut out[2 + 13 * i..2 + 13 * (i + 1)];
        rec[0] = 1;
        rec[1] = c.listen_only as u8;
        let mut put = |at: usize, t: &Timing| {
            rec[at..at + 2].copy_from_slice(&(t.brp - 1).to_le_bytes());
            rec[at + 2] = (t.sjw - 1) as u8;
            rec[at + 3] = (t.tseg1 - 1) as u8;
            rec[at + 4] = (t.tseg2 - 1) as u8;
        };
        put(3, &c.nominal);
        if let Some(d) = &c.data {
            put(8, d);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Timing {
        /// Bit rate for a CAN clock of `clock_hz`, if it divides exactly.
        fn bitrate(&self, clock_hz: u32) -> Option<u32> {
            let div = self.brp as u32 * (1 + self.tseg1 as u32 + self.tseg2 as u32);
            (clock_hz % div == 0).then_some(clock_hz / div)
        }
    }

    /// A packet built by hand, as the host builds it (see the module docs).
    fn host_pack(cmd: u16, payload: &[u8]) -> Vec<u8> {
        let mut sum: u32 = 256 + 256 + payload.len() as u32 + 2 * cmd as u32;
        for w in payload.chunks_exact(2) {
            sum += ((w[0] as u32) << 8) | w[1] as u32;
        }
        let check = ((sum + 0xBEAD) & 0xFFFF) as u16;
        let mut v = vec![0xBE, 0xEF];
        v.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        v.extend_from_slice(&[1, 1]);
        v.extend_from_slice(&cmd.to_be_bytes());
        v.extend_from_slice(payload);
        v.extend_from_slice(&check.to_be_bytes());
        v.extend_from_slice(&[0xDE, 0xAD]);
        v
    }

    #[test]
    fn close_command_matches_the_hosts_bytes() {
        // Close, as `wscanfd` sends it: payload 55 0A.
        let p = host_pack(cmd::CLOSE, &[0x55, 0x0A]);
        let check = (256 + 256 + 2 + 2 * 0x800A + 0x550A + 0xBEAD) & 0xFFFF;
        assert_eq!(p[10..12], (check as u16).to_be_bytes());
        let (pkt, n) = parse(&p).unwrap();
        assert_eq!(n, p.len());
        assert_eq!(
            pkt,
            Packet {
                cmd: cmd::CLOSE,
                payload: &[0x55, 0x0A]
            }
        );
    }

    #[test]
    fn odd_trailing_byte_is_not_summed() {
        assert_eq!(checksum(0x8004, &[1, 2, 3]), checksum(0x8004, &[1, 2, 0xFF]));
        let p = host_pack(0x8004, &[1, 2, 3]);
        let (pkt, _) = parse(&p).unwrap();
        assert_eq!(pkt.payload, &[1, 2, 3]);
    }

    #[test]
    fn round_trip_every_length() {
        let mut buf = [0u8; MAX_PACKET];
        for len in 0..=MAX_PAYLOAD {
            for (i, b) in buf[HEADER_LEN..HEADER_LEN + len].iter_mut().enumerate() {
                *b = (i * 7 + len) as u8;
            }
            let n = frame_in_place(&mut buf, 0x8005, len);
            assert_eq!(n, len + OVERHEAD);
            let expected = host_pack(0x8005, &buf[HEADER_LEN..HEADER_LEN + len]);
            assert_eq!(&buf[..n], &expected[..], "len {len}");
            let (pkt, used) = parse(&buf[..n]).unwrap();
            assert_eq!((pkt.cmd, pkt.payload.len(), used), (0x8005, len, n));
        }
    }

    #[test]
    fn several_packets_in_one_transfer() {
        let mut t = host_pack(cmd::OPEN, &[7; 32]);
        t.extend(host_pack(cmd::DEVICE_INFO, &[]));
        let (a, n) = parse(&t).unwrap();
        let (b, m) = parse(&t[n..]).unwrap();
        assert_eq!(
            (a.cmd, a.payload.len(), b.cmd, b.payload.len()),
            (cmd::OPEN, 32, cmd::DEVICE_INFO, 0)
        );
        assert_eq!(n + m, t.len());
    }

    #[test]
    fn errors() {
        let good = host_pack(cmd::CLOSE, &[0x55, 0x0A]);
        assert_eq!(parse(&good[..11]), Err(ParseError::Short));
        let mut p = good.clone();
        p.push(0); // trailing garbage is not part of this packet
        assert_eq!(parse(&p).unwrap().1, good.len());

        let mut p = good.clone();
        p[0] = 0;
        assert_eq!(parse(&p), Err(ParseError::Head));
        let mut p = good.clone();
        p[3] = 3; // one byte more than there is
        assert_eq!(parse(&p), Err(ParseError::Short));
        let mut p = good.clone();
        p[2..4].copy_from_slice(&501u16.to_be_bytes());
        assert_eq!(parse(&p), Err(ParseError::Length));
        let mut p = good.clone();
        *p.last_mut().unwrap() = 0;
        assert_eq!(parse(&p), Err(ParseError::Tail));
        let mut p = good.clone();
        p[8] ^= 1;
        assert_eq!(parse(&p), Err(ParseError::Checksum));
        let mut p = good.clone();
        p[4] = 2; // pkgall 2: the checksum changes too
        let check = checksum_parts(2, 1, cmd::CLOSE, &[0x55, 0x0A]);
        p[10..12].copy_from_slice(&check.to_be_bytes());
        assert_eq!(parse(&p), Err(ParseError::Split));
    }

    #[test]
    fn open_reply_echoes_the_challenge() {
        let challenge: Vec<u8> = (0..32).collect();
        let mut out = [0xAA; OPEN_LEN];
        open_reply(&challenge, &mut out);
        assert_eq!(&out[..], &challenge[..]);
        open_reply(&[1, 2], &mut out);
        assert_eq!(out[..3], [1, 2, 0]);
    }

    #[test]
    fn device_info_layout() {
        let mut serial = [0u8; SERIAL_LEN];
        serial[..6].copy_from_slice(b"ABC123");
        let info = DeviceInfo {
            hw_version: 0x0200,
            fw_version: 0x0300,
            channels: 2,
            serial,
        };
        let mut out = [0xFF; DEVICE_INFO_LEN];
        device_info_reply(&info, &mut out);
        assert_eq!(out[..8], [0x02, 0x00, 0x03, 0x00, 0, 0, 0, 2]);
        assert_eq!(&out[8..14], b"ABC123");
        assert!(out[14..].iter().all(|b| *b == 0));
    }

    #[test]
    fn init_as_the_kernel_sends_it() {
        // 500k / 2M, FD, normal mode, non-ISO, from `wscanfd`'s ws_chan_init.
        let mut b = [0u8; 32];
        b[..6].copy_from_slice(&[0x55, 0x02, 1, 1, 0, 1]);
        b[10..14].copy_from_slice(&[0xFF; 4]);
        b[18..22].copy_from_slice(&0x0002_5E17u32.to_be_bytes());
        b[22..26].copy_from_slice(&0x0101_0A02u32.to_be_bytes());
        b[30] = 0x80;
        let i = parse_init(&b).unwrap();
        assert_eq!(
            (i.channel, i.fd, i.listen_only, i.non_iso, i.unknown_mode),
            (1, true, false, true, None)
        );
        assert_eq!(
            i.nominal,
            Timing {
                brp: 1,
                sjw: 3,
                tseg1: 95,
                tseg2: 24
            }
        );
        assert_eq!(i.nominal.bitrate(60_000_000), Some(500_000));
        assert_eq!(
            i.data,
            Timing {
                brp: 2,
                sjw: 2,
                tseg1: 11,
                tseg2: 3
            }
        );
        assert_eq!(i.data.bitrate(60_000_000), Some(2_000_000));
        b[4] = 1;
        assert!(parse_init(&b).unwrap().listen_only);
        b[4] = 2;
        assert_eq!(parse_init(&b).unwrap().unknown_mode, Some(2));
        assert_eq!(parse_init(&b[..30]), None);
    }

    #[test]
    fn reference_timings_divide_the_clock() {
        // The Python library's table of known-good timing words.
        for w in [
            0x00022E0Bu32,
            0x00023A0E,
            0x00025E17,
            0x0014BE2F,
            0x0114BE2F,
            0x0314761D,
            0x0314EE3B,
        ] {
            assert!(Timing::from_word(w).bitrate(60_000_000).is_some(), "{w:#x}");
        }
        for w in [
            0x00010702u32,
            0x00010A02,
            0x01000601,
            0x01010702,
            0x01010A02,
            0x03010A02,
            0x04010A02,
        ] {
            assert!(Timing::from_word(w).bitrate(60_000_000).is_some(), "{w:#x}");
        }
        // 7 tq per bit: 60 MHz / 7 has no exact bit rate.
        assert_eq!(
            Timing {
                brp: 1,
                sjw: 1,
                tseg1: 5,
                tseg2: 1
            }
            .bitrate(60_000_000),
            None
        );
    }

    #[test]
    fn small_commands() {
        assert_eq!(start_channel(&[0x55, 0x80, 0x03, 1]), Some(1));
        assert_eq!(channel_at_4(&[0x55, 0x09, 0x29, 0, 1, 0, 0, 0]), Some(1));
        assert_eq!(channel_at_4(&[0x55, 0x09]), None);
        assert_eq!(filter_accept_all(&[0x7E, 1, 0x0F, 0xFF]), Some(1));
        assert_eq!(filter_accept_all(&[0xB0, 1]), None);
    }

    fn classic_tx(id: u32, ext: bool, rtr: bool, dlc: u8, data: &[u8], ch: u8, ttype: u8) -> [u8; 26] {
        let mut b = [0u8; 26];
        b[0] = 0x55;
        b[1] = 0xF1;
        b[4] = ext as u8;
        b[5] = rtr as u8;
        b[6..10].copy_from_slice(&id.to_be_bytes());
        b[10] = dlc;
        b[11..11 + data.len()].copy_from_slice(data);
        b[20] = ch;
        b[21] = ttype;
        b
    }

    #[test]
    fn transmit_classic() {
        let t = parse_transmit(&classic_tx(0x123, false, false, 3, &[1, 2, 3], 1, 2)).unwrap();
        assert_eq!(
            (t.channel, t.id, t.extended, t.rtr, t.fd, t.len, t.echo),
            (1, 0x123, false, false, false, 3, true)
        );
        assert_eq!(t.data[..4], [1, 2, 3, 0]);
        // Remote frame: the DLC stays, no data. Standard IDs are cut to 11 bits.
        let t = parse_transmit(&classic_tx(0xF456, false, true, 4, &[9; 4], 0, 0)).unwrap();
        assert_eq!((t.id, t.rtr, t.len, t.echo, t.data[0]), (0x456, true, 4, false, 0));
        // Extended, DLC above 8 is cut to 8.
        let t = parse_transmit(&classic_tx(0xFFFF_FFFF, true, false, 12, &[7; 8], 0, 3)).unwrap();
        assert_eq!((t.id, t.extended, t.len, t.echo), (0x1FFF_FFFF, true, 8, true));
    }

    #[test]
    fn transmit_fd() {
        let mut b = [0u8; 86];
        b[0] = 0x55;
        b[1] = 0xF2;
        b[4] = 1;
        b[6..10].copy_from_slice(&0x10203u32.to_be_bytes());
        b[10] = 12;
        b[11] = 1;
        b[12] = 1;
        b[13] = 1;
        for i in 0..12 {
            b[14 + i] = i as u8;
        }
        b[81] = 2;
        let t = parse_transmit(&b).unwrap();
        assert_eq!(
            (t.channel, t.id, t.extended, t.fd, t.brs, t.len, t.echo),
            (1, 0x10203, true, true, true, 12, true)
        );
        assert_eq!(t.data[11], 11);
        assert_eq!(t.data[12], 0);
        assert_eq!(parse_transmit(&b[..80]), None);
        assert_eq!(parse_transmit(&[0x55, 0xF3, 0, 0]), None);
    }

    #[test]
    fn records_parse_as_the_host_parses_them() {
        let mut out = [0u8; 80];
        // Standard ID, classic, received.
        let f = RecordFrame {
            id: 0x123,
            extended: false,
            rtr: false,
            fd: false,
            brs: false,
            esi: false,
            dlc: 3,
            data: &[1, 2, 3],
        };
        assert_eq!(write_record(&f, false, 0x0102_0304, &mut out), 21);
        let r0 = u32::from_le_bytes(out[0..4].try_into().unwrap());
        let r1 = u32::from_le_bytes(out[4..8].try_into().unwrap());
        assert_eq!(((r0 >> 18) & 0x7FF, r0 >> 29), (0x123, 0));
        assert_eq!(
            ((r1 >> 16) & 0xF, r1 >> 31, (r1 >> 24) & 0x7F, (r1 >> 21) & 1),
            (3, 1, 127, 0)
        );
        assert_eq!(out[8..16], [1, 2, 3, 0, 0, 0, 0, 0]);
        assert_eq!(out[16], 0x55);
        assert_eq!(out[17..21], [4, 3, 2, 1]);
        // Extended remote frame, echo: ANMF and filter index 0, no data.
        let f = RecordFrame {
            id: 0x1ABCDE,
            extended: true,
            rtr: true,
            fd: false,
            brs: false,
            esi: false,
            dlc: 2,
            data: &[9, 9],
        };
        write_record(&f, true, 0, &mut out);
        let r0 = u32::from_le_bytes(out[0..4].try_into().unwrap());
        let r1 = u32::from_le_bytes(out[4..8].try_into().unwrap());
        assert_eq!((r0 & 0x1FFF_FFFF, (r0 >> 30) & 1, (r0 >> 29) & 1), (0x1ABCDE, 1, 1));
        assert_eq!((r1 >> 24, (r1 >> 16) & 0xF), (0, 2));
        assert_eq!(out[8..10], [0, 0]);
        // CAN FD with BRS and ESI.
        let data: Vec<u8> = (0..64).collect();
        let f = RecordFrame {
            id: 0x321,
            extended: false,
            rtr: false,
            fd: true,
            brs: true,
            esi: true,
            dlc: 15,
            data: &data,
        };
        assert_eq!(write_record(&f, false, 7, &mut out), 76);
        let r0 = u32::from_le_bytes(out[0..4].try_into().unwrap());
        let r1 = u32::from_le_bytes(out[4..8].try_into().unwrap());
        assert_eq!((r0 >> 31, (r1 >> 20) & 3, (r1 >> 16) & 0xF), (1, 3, 15));
        assert_eq!(out[8..72], data[..]);
        assert_eq!(out[72..76], [7, 0, 0, 0]);
    }

    #[test]
    fn status_layout() {
        let mut out = [0xFF; STATUS_LEN];
        status_reply(1, 0x1_0002, 3, 0x0000_070F, &mut out);
        assert_eq!(out[..4], [1, 0, 2, 0]);
        assert_eq!(out[10..12], [0x0F, 0x07]);
        assert_eq!(out[14..16], [3, 0]);
        assert_eq!(out[22..24], [0x0F, 0x07]);
        assert_eq!(out.iter().filter(|b| **b != 0).count(), 7);
    }

    #[test]
    fn para_as_the_selftest_expects() {
        // 500k / 2M on both channels: the bytes `can_selftest.py para` checks.
        let ch = || {
            Some(ParaChannel {
                listen_only: false,
                nominal: Timing::from_word(0x0002_5E17),
                data: Some(Timing::from_word(0x0101_0A02)),
            })
        };
        let mut out = [0xFF; PARA_LEN];
        para_reply(&[ch(), ch()], &mut out);
        let want = [
            0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x02, 0x5E, 0x17, 0x01, 0x00, 0x01, 0x0A, 0x02, 0x01, 0x00, 0x00,
            0x00, 0x00, 0x02, 0x5E, 0x17, 0x01, 0x00, 0x01, 0x0A, 0x02,
        ];
        assert_eq!(out[..want.len()], want);
        assert!(out[want.len()..].iter().all(|b| *b == 0));
        // Channel 1 not configured, channel 0 classic and listen-only.
        let classic = ParaChannel {
            listen_only: true,
            nominal: Timing::from_word(0x0114_BE2F),
            data: None,
        };
        para_reply(&[Some(classic), None], &mut out);
        assert_eq!(out[2..15], [1, 1, 0, 1, 0, 0x14, 0xBE, 0x2F, 0, 0, 0, 0, 0]);
        assert!(out[15..].iter().all(|b| *b == 0));
    }
}

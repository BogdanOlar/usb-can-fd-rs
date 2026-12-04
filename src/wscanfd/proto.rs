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
    /// Device info: no payload; the reply carries the versions and the serial number.
    pub const DEVICE_INFO: u16 = 0x8005;
    /// Close: the host is done with the device.
    pub const CLOSE: u16 = 0x800A;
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

#[cfg(test)]
mod tests {
    use super::*;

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
}

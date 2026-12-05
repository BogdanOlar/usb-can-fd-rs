//! The stock firmware's side: just enough of its protocol to identify the adapter and send it to the boot ROM's drive
//! mode (0x8006, the stock firmware's command to enter the boot ROM's update mode). The firmware's `wscanfd`
//! interface (`src/wscanfd/proto.rs`) documents the framing.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use nusb::Interface;
use nusb::transfer::{Buffer, Bulk, In, Out};

const EP_OUT: u8 = 0x01;
const EP_IN: u8 = 0x81;
const TIMEOUT: Duration = Duration::from_secs(1);

const OPEN: u16 = 0x8001;
const DEVICE_INFO: u16 = 0x8005;
const ENTER_ROM: u16 = 0x8006;

/// The open handshake's challenge, as the stock host software sends it. Only its length matters to this firmware.
const CHALLENGE: [u8; 32] = [
    0xde, 0xff, 0x00, 0x3f, 0xaf, 0x67, 0x43, 0x01, 0xf2, 0x89, 0x82, 0xee, 0xce, 0x2f, 0x22, 0x16, 0xd0, 0x1f, 0x07,
    0x11, 0x5f, 0x68, 0xb3, 0xb1, 0x2c, 0xe9, 0xc2, 0x3e, 0xc8, 0x26, 0x52, 0x36,
];

/// A packet: `0xBEEF | len | 1 | 1 | cmd | payload | check | 0xDEAD`, big endian.
fn packet(cmd: u16, payload: &[u8]) -> Vec<u8> {
    let mut check = (256u16 + 256)
        .wrapping_add(payload.len() as u16)
        .wrapping_add(cmd.wrapping_mul(2));
    for w in payload.as_chunks::<2>().0 {
        check = check.wrapping_add(u16::from_be_bytes(*w));
    }
    check = check.wrapping_add(0xBEAD);
    let mut v = vec![0xBE, 0xEF];
    v.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    v.extend_from_slice(&[1, 1]);
    v.extend_from_slice(&cmd.to_be_bytes());
    v.extend_from_slice(payload);
    v.extend_from_slice(&check.to_be_bytes());
    v.extend_from_slice(&[0xDE, 0xAD]);
    v
}

/// The adapter as the stock firmware describes itself.
pub struct Info {
    pub fw_version: u16,
    pub serial: String,
}

pub struct Stock {
    out: nusb::Endpoint<Bulk, Out>,
    inp: nusb::Endpoint<Bulk, In>,
}

impl Stock {
    pub fn new(iface: &Interface) -> Result<Self> {
        Ok(Self {
            out: iface.endpoint::<Bulk, Out>(EP_OUT)?,
            inp: iface.endpoint::<Bulk, In>(EP_IN)?,
        })
    }

    fn send(&mut self, cmd: u16, payload: &[u8]) -> Result<()> {
        let c = self.out.transfer_blocking(Buffer::from(packet(cmd, payload)), TIMEOUT);
        c.status.with_context(|| format!("sending command {cmd:#06x}"))
    }

    /// Sends a command and returns its reply's payload.
    fn command(&mut self, cmd: u16, payload: &[u8]) -> Result<Vec<u8>> {
        self.send(cmd, payload)?;
        let mut buf = Buffer::new(512);
        buf.set_requested_len(512);
        let c = self.inp.transfer_blocking(buf, TIMEOUT);
        c.status.with_context(|| format!("reply to command {cmd:#06x}"))?;
        let r = &c.buffer[..c.actual_len];
        if r.len() < 12 || r[..2] != [0xBE, 0xEF] || u16::from_be_bytes([r[6], r[7]]) != cmd {
            bail!("unexpected reply to command {cmd:#06x}");
        }
        let len = u16::from_be_bytes([r[2], r[3]]) as usize;
        if r.len() < 12 + len {
            bail!("short reply to command {cmd:#06x}");
        }
        Ok(r[8..8 + len].to_vec())
    }

    /// The handshake, then the device info.
    pub fn open(&mut self) -> Result<Info> {
        self.command(OPEN, &CHALLENGE)?;
        let p = self.command(DEVICE_INFO, &[])?;
        if p.len() < 28 {
            bail!("short device info");
        }
        let serial = p[8..28].iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
        Ok(Info {
            fw_version: u16::from_be_bytes([p[2], p[3]]),
            serial,
        })
    }

    /// Asks for the boot ROM's drive mode. The stock firmware leaves USB about 4.5 s later.
    pub fn enter_rom(&mut self) -> Result<()> {
        self.command(ENTER_ROM, &[0x55, 0x06]).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_packet() {
        // The checksum as the firmware's host tests compute it.
        let check = ((256 + 256 + 2 + 2 * 0x800A + 0x550A + 0xBEAD) & 0xFFFF) as u16;
        let p = packet(0x800A, &[0x55, 0x0A]);
        assert_eq!(p[..8], [0xBE, 0xEF, 0, 2, 1, 1, 0x80, 0x0A]);
        assert_eq!(p[10..12], check.to_be_bytes());
        assert_eq!(p[12..], [0xDE, 0xAD]);
    }
}

//! Finding the adapter on USB, in whatever state it is, and sending it to the boot ROM's drive mode.

use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use nusb::transfer::{ControlOut, ControlType, Recipient};
use nusb::{DeviceInfo, MaybeFuture};

use crate::out;
use crate::stock::Stock;

/// This firmware, `gs-usb` builds.
const GS_USB: (u16, u16) = (0x1d50, 0x606f);
/// This firmware's `wscanfd` builds, and the stock firmware.
const WSCANFD: (u16, u16) = (0x04d8, 0x0053);
/// The boot ROM's DFU mode.
const ROM_DFU: (u16, u16) = (0x1fc9, 0x001e);
/// The boot ROM's drive mode (USB mass storage).
pub const ROM_DRIVE: (u16, u16) = (0x1fc9, 0x001c);

/// This firmware's request to its DFU interface: hand over to the boot ROM's drive mode (`src/dfu.rs`).
const ENTER_DRIVE: u8 = 1;
/// How long the stock firmware may take to show the drive (it takes ~4.5 s).
const STOCK_WAIT: Duration = Duration::from_secs(12);
/// How long this firmware may take (~1 s).
const OURS_WAIT: Duration = Duration::from_secs(6);
/// How long the user gets to unplug, and to plug in again.
const REPLUG_WAIT: Duration = Duration::from_secs(120);
/// After the adapter appears: time for the OS and its drivers to finish with it before the tool talks to it.
const SETTLE: Duration = Duration::from_secs(3);
/// The stock firmware sometimes hangs on the way into the ROM: how often to have the user replug and try again.
const STOCK_ATTEMPTS: u32 = 3;

/// The adapter isn't on USB (the error; [`NOT_FOUND_HELP`] says what may help).
#[derive(Debug)]
pub struct NotFound;

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("no adapter found on USB (looked for 1d50:606f, 04d8:0053, 1fc9:001c and 1fc9:001e)")
    }
}

impl std::error::Error for NotFound {}

/// Windows lists a USB device for programs only once it has a driver, and has none for the stock firmware.
pub const NOT_FOUND_HELP: Option<&str> = if cfg!(windows) {
    Some(
        "with the original firmware, Windows needs a driver for the adapter first (without one, Device Manager shows \
         an unknown device, code 28). You can either use Waveshare's drivers from their software package, OR \
         WinUSB, assigned with Zadig (see the README).",
    )
} else {
    None
};

/// What's on USB.
pub enum State {
    /// This firmware, with the number of its DFU interface.
    Ours { info: DeviceInfo, dfu: u8 },
    /// The stock firmware (04d8:0053 without a DFU interface).
    Stock(DeviceInfo),
    /// The boot ROM's DFU mode.
    RomDfu,
    /// The boot ROM's drive mode.
    RomDrive,
}

fn id(d: &DeviceInfo) -> (u16, u16) {
    (d.vendor_id(), d.product_id())
}

fn adapters() -> Result<Vec<DeviceInfo>> {
    let all = nusb::list_devices().wait().context("listing USB devices")?;
    Ok(all
        .filter(|d| [GS_USB, WSCANFD, ROM_DFU, ROM_DRIVE].contains(&id(d)))
        .collect())
}

fn dfu_interface(d: &DeviceInfo) -> Option<u8> {
    d.interfaces()
        .find(|i| (i.class(), i.subclass(), i.protocol()) == (0xFE, 0x01, 0x01))
        .map(|i| i.interface_number())
}

/// The build's name from the DFU interface's name, "usb-can-fd-rs DFU <version> <build> (<commit>)" (from 1.0.2 on;
/// `src/dfu.rs`), as the OS cached it: the device isn't opened. `None` for older builds, or where the OS doesn't
/// keep interface strings.
fn build_name(info: &DeviceInfo, dfu: u8) -> Option<&str> {
    let name = info
        .interfaces()
        .find(|i| i.interface_number() == dfu)?
        .interface_string()?;
    let mut words = name.strip_prefix("usb-can-fd-rs DFU ")?.split(' ');
    let _version = words.next()?;
    words.next().filter(|w| !w.starts_with('('))
}

/// The one adapter on USB, if any. More than one is refused: the tool can't tell which the user means.
pub fn find() -> Result<Option<State>> {
    let mut found = adapters()?;
    if found.len() > 1 {
        bail!(
            "{} adapters (or LPC546xx boot ROMs) found on USB: unplug all but one",
            found.len()
        );
    }
    let Some(d) = found.pop() else { return Ok(None) };
    Ok(Some(match id(&d) {
        ROM_DRIVE => State::RomDrive,
        ROM_DFU => State::RomDfu,
        _ => match dfu_interface(&d) {
            Some(dfu) => State::Ours { info: d, dfu },
            None if id(&d) == WSCANFD => State::Stock(d),
            None => bail!("an adapter with this firmware's USB ID but no DFU interface: a build too old for this tool"),
        },
    }))
}

pub fn describe(state: &State) -> String {
    match state {
        State::Ours { info, dfu } => format!(
            "usb-can-fd-rs, {} build, version {:x}.{:x}.{:x}, serial {}",
            build_name(info, *dfu).unwrap_or(if id(info) == GS_USB { "gs-usb" } else { "wscanfd" }),
            info.device_version() >> 8,
            (info.device_version() >> 4) & 0xF,
            info.device_version() & 0xF,
            info.serial_number().unwrap_or("?"),
        ),
        State::Stock(_) => "the stock firmware".into(),
        State::RomDfu => "the boot ROM's DFU mode".into(),
        State::RomDrive => "the boot ROM's drive mode".into(),
    }
}

fn wait_for(what: (u16, u16), timeout: Duration) -> Result<bool> {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if adapters()?.iter().any(|d| id(d) == what) {
            return Ok(true);
        }
        sleep(Duration::from_millis(200));
    }
    Ok(false)
}

fn open_error(e: nusb::Error) -> anyhow::Error {
    let hint = if cfg!(target_os = "linux") && e.kind() == nusb::ErrorKind::PermissionDenied {
        "\nInstall tools/udev/70-usb-can-fd-rs.rules (or run as root), then replug the adapter."
    } else {
        ""
    };
    anyhow::anyhow!("opening the adapter: {e}{hint}")
}

fn enter_from_ours(info: &DeviceInfo, dfu: u8) -> Result<()> {
    let dev = info.open().wait().map_err(open_error)?;
    let iface = dev.detach_and_claim_interface(dfu).wait().map_err(open_error)?;
    iface
        .control_out(
            ControlOut {
                control_type: ControlType::Vendor,
                recipient: Recipient::Interface,
                request: ENTER_DRIVE,
                value: 0,
                index: dfu as u16,
                data: &[],
            },
            Duration::from_secs(1),
        )
        .wait()
        .context("the request to enter the drive mode was refused (a build without it: update it with dfu-util)")
}

fn enter_from_stock(info: &DeviceInfo) -> Result<String> {
    let dev = info.open().wait().map_err(open_error)?;
    let iface = dev.detach_and_claim_interface(0).wait().map_err(open_error)?;
    let mut stock = Stock::new(&iface)?;
    let i = stock.open().context("talking to the stock firmware")?;
    out::info(format!(
        "serial {}, firmware {:x}.{:02x}",
        i.serial,
        i.fw_version >> 8,
        i.fw_version & 0xFF
    ));
    stock.enter_rom()?;
    Ok(i.serial)
}

/// Waits for the user to unplug the adapter (it may be gone already, hung in the ROM) and plug it in again.
fn wait_for_replug(what: (u16, u16)) -> Result<()> {
    let end = Instant::now() + REPLUG_WAIT;
    while adapters()?.iter().any(|d| id(d) == what) {
        if Instant::now() >= end {
            bail!("the adapter wasn't unplugged");
        }
        sleep(Duration::from_millis(200));
    }
    if !wait_for(what, REPLUG_WAIT)? {
        bail!("the adapter wasn't plugged in again");
    }
    // Let the OS finish with it (a kernel driver may still be talking to it).
    sleep(SETTLE);
    Ok(())
}

/// Brings the adapter into the boot ROM's drive mode, from whatever state it's in. Returns its serial number if it
/// told it on the way.
pub fn enter_drive() -> Result<Option<String>> {
    let mut serial = None;
    for attempt in 1..=STOCK_ATTEMPTS {
        let Some(state) = find()? else {
            bail!(NotFound);
        };
        out::info(format!("found {}", describe(&state)));
        match state {
            State::RomDrive => return Ok(serial),
            State::RomDfu => bail!(
                "the adapter is waiting in the boot ROM's DFU mode: unplug it, plug it in again and start over \
                 (or finish with dfu-util)"
            ),
            State::Ours { info, dfu } => {
                out::info("sending it to the boot ROM's drive mode");
                serial = info.serial_number().map(str::to_owned);
                enter_from_ours(&info, dfu)?;
                if wait_for(ROM_DRIVE, OURS_WAIT)? {
                    return Ok(serial);
                }
                bail!("the drive didn't appear: unplug the adapter, plug it in again and start over");
            }
            State::Stock(info) => {
                // The tool may have been started right after the adapter was plugged in.
                sleep(SETTLE);
                out::info("sending it to the boot ROM's drive mode (takes about 5 s)");
                serial = Some(enter_from_stock(&info)?);
                if wait_for(ROM_DRIVE, STOCK_WAIT)? {
                    return Ok(serial);
                }
                // A known hiccup of the stock firmware: sometimes it hangs on the way. A power cycle starts it again,
                // the flash untouched.
                if attempt == STOCK_ATTEMPTS {
                    break;
                }
                out::warning(
                    "the drive didn't appear (the stock firmware sometimes hangs on the way; nothing was written)",
                );
                out::action("unplug the adapter and plug it in again, to try again");
                wait_for_replug(WSCANFD)?;
            }
        }
    }
    bail!("the stock firmware didn't enter the drive mode in {STOCK_ATTEMPTS} attempts")
}

/// Waits for the adapter to start a firmware after the user's replug.
pub fn wait_for_firmware(timeout: Duration) -> Result<Option<String>> {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if let Some(state) = find()?
            && !matches!(state, State::RomDrive | State::RomDfu)
        {
            return Ok(Some(describe(&state)));
        }
        sleep(Duration::from_millis(300));
    }
    Ok(None)
}

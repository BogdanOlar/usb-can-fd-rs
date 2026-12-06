//! A USB DFU runtime interface (DFU 1.1, section 4.1), for firmware updates without a debug probe: on `DFU_DETACH`
//! the firmware hands over to the boot ROM's DFU mode ([`rom_isp`](crate::rom_isp)), where `dfu-util` writes the
//! new image; the ROM then starts it.
//!
//! The same interface takes one vendor request, [`ENTER_DRIVE`]: the firmware then hands over to the ROM's drive
//! mode (USB mass storage), where an image is written by copying a file. That works on every OS without a driver
//! (Windows has none for the ROM's DFU mode). `dfu-util` can't send it; any libusb tool can.
//!
//! `dfu-util -d 1d50:606f,1fc9:001e -a 0 -D firmware.bin` (`04d8:0053` for `wscanfd` builds): the first ID is this
//! device (runtime), the second the ROM's DFU mode. In both builds it's interface 1: the host drivers (`gs_usb`,
//! `wscanfd`) bind interface 0 only.

use defmt::info;
use embassy_executor::Spawner;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer};
use embassy_usb::control::{InResponse, OutResponse, Recipient, Request, RequestType};
use embassy_usb::driver::Driver;
use embassy_usb::types::{InterfaceNumber, StringIndex};
use embassy_usb::{Builder, Handler, msos};
use static_cell::StaticCell;

use crate::{leds, rom_isp};

/// The interface's name, with the running firmware's version, build and commit (`dfu-util -l`, `lsusb -v`), e.g.
/// "usb-can-fd-rs DFU 1.0.2 gs-usb (v1.0.2)". The flasher reads the build from it: keep the form
/// "usb-can-fd-rs DFU <version> <build> (<commit>)".
const NAME: &str = concat!(
    "usb-can-fd-rs DFU ",
    env!("CARGO_PKG_VERSION"),
    " ",
    crate::build_name!(),
    " (",
    env!("GIT_DESCRIBE"),
    ")"
);
/// The smallest control buffer the device may have: `embassy-usb` writes the name's string descriptor there (2
/// header bytes, UTF-16, and it wants one byte to spare) and panics if it doesn't fit. Hosts read the name at any
/// time (udev, fwupd, `lsusb -v`).
pub const CONTROL_BUF_MIN: usize = 2 + 2 * NAME.len() + 1;
/// This interface's own device interface GUID, for Windows (WinUSB): `dfu-util` finds it through libusb.
const DEVICE_INTERFACE_GUID: &str = "{a4e80653-1528-415d-985a-f7c47ed5a660}";

/// DFU class requests (DFU 1.1, table 3.2).
const DFU_DETACH: u8 = 0;
const DFU_GETSTATUS: u8 = 3;
const DFU_GETSTATE: u8 = 5;
/// The runtime state: application idle.
const APP_IDLE: u8 = 0;

/// Vendor request (OUT, to this interface, `wValue` 0, no data): hand over to the boot ROM's drive mode.
pub const ENTER_DRIVE: u8 = 1;

/// DFU functional descriptor (DFU 1.1, table 4.2): type, and its attributes, which describe the DFU mode (the
/// ROM's): download, upload, manifestation tolerant, detaches by itself.
const DFU_FUNCTIONAL: u8 = 0x21;
const ATTRIBUTES: u8 = 0x0F;
/// How long the device waits for a USB reset after `DFU_DETACH` (it doesn't: it detaches by itself).
const DETACH_TIMEOUT_MS: u16 = 1000;
/// The ROM's DFU transfer size.
const TRANSFER_SIZE: u16 = 512;
/// The time the control transfer's status stage gets before the ROM takes over the USB controller.
/// Also long enough for the LEDs to show the update ([`leds::detach`]).
const DETACH_DELAY: Duration = Duration::from_millis(50);
const _: () = core::assert!(DETACH_DELAY.as_ticks() >= 2 * leds::TICK.as_ticks());

static DETACH: Signal<CriticalSectionRawMutex, rom_isp::Mode> = Signal::new();

/// Adds the DFU runtime interface (a function of its own) and starts the task that detaches. With `winusb`, the
/// function gets MS OS 2.0 descriptors (WinUSB and its own GUID): the device must have the descriptor set
/// (`Builder::msos_descriptor`).
pub fn add<'d, D: Driver<'d>>(spawner: Spawner, builder: &mut Builder<'d, D>, winusb: bool) {
    static HANDLER: StaticCell<Dfu> = StaticCell::new();
    let name = builder.string();
    let mut function = builder.function(0xFE, 0x01, 0x01);
    if winusb {
        function.msos_feature(msos::CompatibleIdFeatureDescriptor::new("WINUSB", ""));
        function.msos_feature(msos::RegistryPropertyFeatureDescriptor::new(
            "DeviceInterfaceGUIDs",
            msos::PropertyData::RegMultiSz(&[DEVICE_INTERFACE_GUID]),
        ));
    }
    let mut interface = function.interface();
    let iface = interface.interface_number();
    let mut alt = interface.alt_setting(0xFE, 0x01, 0x01, Some(name));
    let [t0, t1] = DETACH_TIMEOUT_MS.to_le_bytes();
    let [s0, s1] = TRANSFER_SIZE.to_le_bytes();
    alt.descriptor(DFU_FUNCTIONAL, &[ATTRIBUTES, t0, t1, s0, s1, 0x10, 0x01]);
    drop(function);
    builder.handler(HANDLER.init(Dfu { iface, name }));
    spawner.spawn(detach_task().unwrap());
}

#[embassy_executor::task]
async fn detach_task() -> ! {
    let mode = DETACH.wait().await;
    leds::detach();
    Timer::after(DETACH_DELAY).await;
    info!("DFU: detach, to the boot ROM's {} mode", mode);
    rom_isp::reinvoke_usb1(mode)
}

struct Dfu {
    iface: InterfaceNumber,
    name: StringIndex,
}

impl Dfu {
    /// A request to this interface of type `t`.
    fn ours(&self, req: &Request, t: RequestType) -> bool {
        req.request_type == t && req.recipient == Recipient::Interface && req.index == u8::from(self.iface) as u16
    }
}

impl Handler for Dfu {
    fn control_out(&mut self, req: Request, data: &[u8]) -> Option<OutResponse> {
        if self.ours(&req, RequestType::Class) {
            return Some(match req.request {
                DFU_DETACH => {
                    DETACH.signal(rom_isp::Mode::Dfu);
                    OutResponse::Accepted
                }
                _ => OutResponse::Rejected,
            });
        }
        if self.ours(&req, RequestType::Vendor) {
            return Some(match (req.request, req.value, data.len()) {
                (ENTER_DRIVE, 0, 0) => {
                    DETACH.signal(rom_isp::Mode::Drive);
                    OutResponse::Accepted
                }
                _ => OutResponse::Rejected,
            });
        }
        None
    }

    fn control_in<'a>(&'a mut self, req: Request, buf: &'a mut [u8]) -> Option<InResponse<'a>> {
        if !self.ours(&req, RequestType::Class) {
            return None;
        }
        Some(match req.request {
            // Status OK, no poll timeout, state, no string.
            DFU_GETSTATUS => {
                buf[..6].copy_from_slice(&[0, 0, 0, 0, APP_IDLE, 0]);
                InResponse::Accepted(&buf[..6])
            }
            DFU_GETSTATE => {
                buf[0] = APP_IDLE;
                InResponse::Accepted(&buf[..1])
            }
            _ => InResponse::Rejected,
        })
    }

    fn get_string(&mut self, index: StringIndex, _lang_id: u16) -> Option<&str> {
        (index == self.name).then_some(NAME)
    }
}

//! The boot ROM's In-System Programming over USB1 (UM10912 ch. 3 and 5): IAP command 57, `ReinvokeISP`.
//!
//! Two modes on USB1:
//! - **DFU:** the ROM enumerates as `1fc9:001e` (alt 0 "FLASH", alt 1 "RAM"); `dfu-util -a 0 -D firmware.bin` writes
//!   the flash from address 0, and after the download the ROM starts the new firmware by itself.
//! - **Drive** (mass storage): `1fc9:001c` "LPC MCU IFLASH", a FAT drive labelled `CRP DISABLD` holding the flash as
//!   `firmware.bin`. Deleting that file erases the whole flash; copying an image there (or writing over the file in
//!   place) programs it from address 0. The new firmware starts at the next reset (replug). No driver needed on any
//!   OS.

use lpc54616_hal::pac;

/// The IAP entry point (Thumb).
const IAP_ENTRY: usize = 0x0300_0205;
/// IAP command `ReinvokeISP`.
const REINVOKE_ISP: u32 = 57;

/// The ROM's USB ISP mode.
#[derive(Copy, Clone, PartialEq, Eq, defmt::Format)]
pub enum Mode {
    /// USB DFU (`1fc9:001e`).
    Dfu,
    /// USB mass storage (`1fc9:001c`).
    Drive,
}

/// Leaves the firmware for the boot ROM's USB ISP on USB1, in `mode`. Doesn't return unless the ROM refuses (ISP
/// entry from IAP disabled by ECRP or OTP; not the case on this board): then it halts.
pub fn reinvoke_usb1(mode: Mode) -> ! {
    // UM10912 table 80: byte 0 0xAA selects DFU (any other value mass storage), byte 1 = 9 is USB1, bytes 2..6
    // zero, byte 7 the XOR of the others.
    let mut param = [0u8; 8];
    param[0] = match mode {
        Mode::Dfu => 0xAA,
        Mode::Drive => 0,
    };
    param[1] = 9;
    param[7] = param[..7].iter().fold(0, |a, b| a ^ b);
    let command = [REINVOKE_ISP, param.as_ptr() as u32, 0, 0, 0];
    let mut result = [0u32; 5];

    cortex_m::interrupt::disable();
    // SAFETY: interrupts are off and no code of this firmware runs again (the ROM doesn't return when it accepts);
    // the registers written here aren't touched by anything else from now on.
    unsafe {
        // No interrupt of ours may reach the ROM's vector table.
        let nvic = &*cortex_m::peripheral::NVIC::PTR;
        for i in 0..nvic.icer.len() {
            nvic.icer[i].write(!0);
            nvic.icpr[i].write(!0);
        }
        // Both M_CANs held in reset: off the bus (no ACKs, no retransmissions) while the ROM runs.
        pac::SYSCON.presetctrlset1().write(|w| {
            w.set_mcan0_rst(true);
            w.set_mcan1_rst(true);
        });
        // Soft disconnect, so the host sees this device leave before the ROM's arrives.
        pac::USBHSD.devcmdstat().modify(|w| {
            w.set_setup(false);
            w.set_dcon_c(false);
            w.set_dsus_c(false);
            w.set_dres_c(false);
            w.set_dcon(false);
        });
        cortex_m::asm::delay(crate::CORE_HZ / 10);
        let iap: extern "C" fn(*const u32, *mut u32) = core::mem::transmute(IAP_ENTRY);
        iap(command.as_ptr(), result.as_mut_ptr());
    }
    defmt::error!("ROM ISP refused: status {}", result[0]);
    loop {
        cortex_m::asm::wfi();
    }
}

//! Firmware images: checks before anything is written, and the layout of the flash.

use anyhow::{Result, bail};

/// The LPC54616J512's flash.
pub const FLASH_SIZE: usize = 512 * 1024;
/// What the boot ROM's drive shows as `firmware.bin`: the flash, then 4 KB of zeros.
pub const DRIVE_FILE_SIZE: usize = FLASH_SIZE + 4096;
/// The image's Enhanced Code Read Protection word (UM10912, ch. 3).
const ECRP_OFFSET: usize = 0x20;
/// No restrictions: debug port and every ISP entry open.
pub const ECRP_OPEN: u32 = 0xFFFF_FFFF;
/// The vector table: 16 exceptions and the LPC54616's 57 interrupts.
const VECTORS: usize = 16 + 57;
/// Found in every build of this firmware (crate name, USB strings).
const OUR_MARK: &[u8] = b"usb-can-fd-rs";

fn word(image: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(image[4 * i..4 * i + 4].try_into().unwrap())
}

/// Whether `image` is a build of this firmware.
pub fn is_ours(image: &[u8]) -> bool {
    image.windows(OUR_MARK.len()).any(|w| w == OUR_MARK)
}

/// The image's ECRP word.
pub fn ecrp(image: &[u8]) -> u32 {
    word(image, ECRP_OFFSET / 4)
}

/// Turns a file into a flash image, or refuses it. Takes a raw binary (`rust-objcopy -O binary`) or a backup of the
/// drive's `firmware.bin` (cut to the flash). The checks keep the adapter from ending up with a flash the boot ROM
/// won't start: then it no longer appears on USB at all, and only a debug probe gets it back.
pub fn load(file: &[u8]) -> Result<Vec<u8>> {
    if file.starts_with(b"\x7fELF") {
        bail!("an ELF file: convert it to a binary first (`rust-objcopy -O binary <elf> firmware.bin`)");
    }
    let image = match file.len() {
        // A backup from the drive: the flash and 4 KB of zeros.
        DRIVE_FILE_SIZE if file[FLASH_SIZE..].iter().all(|&b| b == 0) => &file[..FLASH_SIZE],
        n if n > FLASH_SIZE => bail!("{n} bytes: larger than the flash ({FLASH_SIZE} bytes)"),
        n if n < 0x100 => bail!("{n} bytes: too short for a firmware image"),
        _ => file,
    };
    // The boot ROM starts an image only if the first 8 vectors sum to 0 (word 7 is the checksum).
    let sum = (0..8).fold(0u32, |s, i| s.wrapping_add(word(image, i)));
    if sum != 0 {
        bail!("not a bootable image for this chip (vector checksum {sum:#010x}, should be 0)");
    }
    let (sp, reset) = (word(image, 0), word(image, 1));
    let sram = (0x2000_0000..=0x2002_8000).contains(&sp) || (0x0400_0000..=0x0400_8000).contains(&sp);
    if !sram || reset & 1 == 0 {
        bail!("not a bootable image for this chip (stack {sp:#010x}, reset vector {reset:#010x})");
    }
    // Every handler in the vector table must be in the image, which also catches most cut-off files. Word 7 is the
    // checksum, word 8 the ECRP word; unused entries are 0 (or erased flash).
    for i in (1..VECTORS).filter(|&i| i != 7 && i != 8) {
        let v = word(image, i);
        if v != 0 && v != 0xFFFF_FFFF && (v & !1) as usize >= image.len() {
            bail!(
                "cut off: vector {i} ({v:#010x}) points past the end of the image ({} bytes)",
                image.len()
            );
        }
    }
    Ok(image.to_vec())
}

/// `image` padded with erased flash (0xFF) to the whole flash, so writing it in place leaves nothing of the old
/// firmware behind.
pub fn padded(image: &[u8]) -> Vec<u8> {
    let mut v = image.to_vec();
    v.resize(FLASH_SIZE, 0xFF);
    v
}

//! The adapter's serial number, from the EEPROM (read-only: the HAL's driver can't write).

use lpc54616_hal::eeprom::Eeprom;
use lpc54616_hal::{Peri, peripherals};

/// Length of the serial number.
pub const LEN: usize = 20;

/// Where the serial number is: page 2.
const OFFSET: usize = 0x100;

/// Reads the serial number: 20 bytes, ASCII, unprintable bytes replaced by 0.
pub fn read(eeprom: Peri<'_, peripherals::EEPROM>) -> [u8; LEN] {
    let mut raw = [0u8; LEN];
    // The range is inside the EEPROM, so this can't fail.
    Eeprom::new(eeprom).read(OFFSET, &mut raw).unwrap();
    decode(raw)
}

/// Each 32-bit word is stored with its bytes reversed ("CBSU" for "USBC").
fn decode(mut raw: [u8; LEN]) -> [u8; LEN] {
    for word in raw.as_chunks_mut::<4>().0 {
        word.reverse();
    }
    for b in raw.iter_mut() {
        if !(0x20..0x7F).contains(b) {
            *b = 0;
        }
    }
    raw
}

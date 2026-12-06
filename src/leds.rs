//! The four red/blue LEDs: PWR, CAN1, CAN2 and SYS.
//!
//! Each LED is a red and a blue LED in anti-parallel between two GPIOs: pin A high and B low = red, A low and B high =
//! blue, both low = off.
//!
//! What they show:
//! - at start, all four blue then all four red (a lamp test, [`LAMP_TEST`] each);
//! - **PWR**: red while the firmware runs;
//! - **SYS**: off until a USB host configures the device, then blue (off again while the host suspends it); red when
//!   handing over to the boot ROM for a firmware update ([`detach`]);
//! - **CAN1, CAN2**, the channel's state:
//!   - off: the channel isn't on the bus;
//!   - blue: on the bus, error active. A frame received or sent (ACKed) turns it off briefly;
//!   - a short red flash: a problem while error active: a frame dropped (no ACK in time, a failed one-shot attempt),
//!     a protocol error on the bus, received frames lost;
//!   - red: error warning or error passive (traffic still turns it off briefly);
//!   - red blinking: bus-off, until the channel has recovered;
//!   - blue and red in turn: identify (`gs_usb`: `ethtool -p canN`), above everything else.
//!
//! The channel tasks only set flags ([`Chan::mark_activity`](crate::can_chan::Chan::mark_activity),
//! [`Chan::mark_trouble`](crate::can_chan::Chan::mark_trouble)), one store each; this module's task looks at them and
//! at the bus state every [`TICK`].

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_time::{Duration, Ticker, Timer};
use embassy_usb::Handler;
use lpc54616_hal::Peri;
use lpc54616_hal::can::BusState;
use lpc54616_hal::gpio::{Level, Output, Pin};
use static_cell::StaticCell;

use crate::can_chan::CHANNELS;

/// How often the LEDs are updated.
pub const TICK: Duration = Duration::from_millis(25);
/// Each colour of the lamp test.
const LAMP_TEST: Duration = Duration::from_millis(250);
/// Traffic: the LED goes off this many ticks (50 ms), then stays on at least as long.
const ACTIVITY_TICKS: u8 = 2;
/// A problem: a red flash this many ticks long (100 ms), then the normal colour at least [`ACTIVITY_TICKS`].
const TROUBLE_TICKS: u8 = 4;
/// Bus-off: red blinking, this many ticks on and as many off (4 Hz).
const BUS_OFF_HALF: u32 = 5;
/// Identify: blue and red in turn, this many ticks each (as candleLight: 100 ms).
const IDENTIFY_HALF: u32 = 4;

/// Per channel: identify requested by the host.
static IDENTIFY: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
/// The device is configured by a USB host.
static USB_CONFIGURED: AtomicBool = AtomicBool::new(false);
/// The USB bus is suspended (the host sleeps).
static USB_SUSPENDED: AtomicBool = AtomicBool::new(false);
/// Handing over to the boot ROM for an update (its DFU or drive mode).
static DETACHING: AtomicBool = AtomicBool::new(false);

/// Turns channel `ch`'s identify blinking on or off.
#[cfg_attr(not(feature = "gs-usb"), allow(dead_code))]
pub fn identify(ch: usize, on: bool) {
    if let Some(i) = IDENTIFY.get(ch) {
        i.store(on, Ordering::Relaxed);
    }
}

/// Stops identify on every channel (the host is gone or starts over).
#[cfg_attr(not(feature = "gs-usb"), allow(dead_code))]
pub fn identify_off_all() {
    for i in &IDENTIFY {
        i.store(false, Ordering::Relaxed);
    }
}

/// The firmware is about to hand over to the boot ROM for an update: CAN LEDs off, SYS red. They keep that state
/// while the ROM runs, unless the ROM changes those pins. Takes effect within one [`TICK`].
pub fn detach() {
    DETACHING.store(true, Ordering::Relaxed);
}

/// One red/blue LED.
pub struct Led {
    /// High = red.
    red: Output<'static>,
    /// High = blue.
    blue: Output<'static>,
}

impl Led {
    /// An LED from its two pins (high = red, high = blue), off.
    pub fn new(red: Peri<'static, impl Pin>, blue: Peri<'static, impl Pin>) -> Self {
        Self {
            red: Output::new(red, Level::Low),
            blue: Output::new(blue, Level::Low),
        }
    }

    fn set(&mut self, c: Colour) {
        match c {
            Colour::Off => {
                self.red.set_low();
                self.blue.set_low();
            }
            Colour::Red => {
                self.blue.set_low();
                self.red.set_high();
            }
            Colour::Blue => {
                self.red.set_low();
                self.blue.set_high();
            }
        }
    }
}

/// The board's LEDs.
pub struct Leds {
    pub pwr: Led,
    pub can: [Led; 2],
    pub sys: Led,
}

impl Leds {
    fn all(&mut self, c: Colour) {
        self.pwr.set(c);
        self.can[0].set(c);
        self.can[1].set(c);
        self.sys.set(c);
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Colour {
    Off,
    Red,
    Blue,
}

/// A CAN LED's short flashes (traffic, problems) over its steady colour.
#[derive(Default)]
struct Flash {
    /// Ticks of the flash left.
    left: u8,
    /// Red; else off.
    red: bool,
    /// Ticks of the steady colour left before the next flash may start.
    gap: u8,
}

impl Flash {
    /// The colour for this tick, over `base`. Takes a pending flag only when a flash may start, so nothing is lost
    /// while one shows; traffic that goes on keeps the LED flickering.
    fn step(&mut self, ch: usize, base: Colour) -> Colour {
        if self.left > 0 {
            self.left -= 1;
            if self.left == 0 {
                self.gap = ACTIVITY_TICKS;
            }
            return if self.red { Colour::Red } else { Colour::Off };
        }
        if self.gap > 0 {
            self.gap -= 1;
            return base;
        }
        let chan = &CHANNELS[ch];
        let trouble = chan.take_trouble();
        let activity = chan.take_activity();
        if trouble && base == Colour::Blue {
            self.red = true;
            self.left = TROUBLE_TICKS - 1;
            Colour::Red
        } else if trouble || activity {
            self.red = false;
            self.left = ACTIVITY_TICKS - 1;
            Colour::Off
        } else {
            base
        }
    }

    /// Forgets the flash and any pending flags (the LED shows something else meanwhile).
    fn clear(&mut self, ch: usize) {
        *self = Self::default();
        CHANNELS[ch].take_trouble();
        CHANNELS[ch].take_activity();
    }
}

/// Runs the LEDs forever.
#[embassy_executor::task]
pub async fn task(mut leds: Leds) -> ! {
    leds.all(Colour::Blue);
    Timer::after(LAMP_TEST).await;
    leds.all(Colour::Red);
    Timer::after(LAMP_TEST).await;
    leds.all(Colour::Off);
    leds.pwr.set(Colour::Red);

    let mut flash = [Flash::default(), Flash::default()];
    let mut ticker = Ticker::every(TICK);
    let mut tick: u32 = 0;
    loop {
        if DETACHING.load(Ordering::Relaxed) {
            leds.can[0].set(Colour::Off);
            leds.can[1].set(Colour::Off);
            leds.sys.set(Colour::Red);
        } else {
            for (ch, f) in flash.iter_mut().enumerate() {
                let c = if IDENTIFY[ch].load(Ordering::Relaxed) {
                    f.clear(ch);
                    if (tick / IDENTIFY_HALF).is_multiple_of(2) {
                        Colour::Blue
                    } else {
                        Colour::Red
                    }
                } else {
                    match CHANNELS[ch].bus_status().state {
                        None => {
                            f.clear(ch);
                            Colour::Off
                        }
                        Some(BusState::BusOff) => {
                            f.clear(ch);
                            if (tick / BUS_OFF_HALF).is_multiple_of(2) {
                                Colour::Red
                            } else {
                                Colour::Off
                            }
                        }
                        Some(BusState::ErrorActive) => f.step(ch, Colour::Blue),
                        Some(BusState::ErrorWarning | BusState::ErrorPassive) => f.step(ch, Colour::Red),
                    }
                };
                leds.can[ch].set(c);
            }
            let usb = USB_CONFIGURED.load(Ordering::Relaxed) && !USB_SUSPENDED.load(Ordering::Relaxed);
            leds.sys.set(if usb { Colour::Blue } else { Colour::Off });
        }
        tick = tick.wrapping_add(1);
        ticker.next().await;
    }
}

/// Lets SYS follow the USB device's state.
pub fn add_usb_handler<'d, D: embassy_usb::driver::Driver<'d>>(builder: &mut embassy_usb::Builder<'d, D>) {
    static HANDLER: StaticCell<UsbState> = StaticCell::new();
    builder.handler(HANDLER.init(UsbState));
}

/// Follows the USB device's state for SYS.
struct UsbState;

impl Handler for UsbState {
    fn configured(&mut self, configured: bool) {
        USB_CONFIGURED.store(configured, Ordering::Relaxed);
    }

    fn reset(&mut self) {
        USB_CONFIGURED.store(false, Ordering::Relaxed);
        USB_SUSPENDED.store(false, Ordering::Relaxed);
    }

    fn suspended(&mut self, suspended: bool) {
        USB_SUSPENDED.store(suspended, Ordering::Relaxed);
    }
}

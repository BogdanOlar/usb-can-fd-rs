//! One task per CAN channel, shared by the host interfaces.
//!
//! The task owns its M_CAN: it builds a `Can` when the channel starts and drops it to stop or reconfigure. The host
//! interface talks to it through the channel's [`Chan`]:
//! - [`Chan::control`]: configure, start, stop, clear, status (one at a time; waits for the result);
//! - [`Chan::tx`]: frames to send. While it's full the interface stops reading USB, so the host waits (NAKs);
//! - [`Chan::events`]: received frames and echoes, for the interface's IN endpoint.
//!
//! Sending: at most [`MAX_IN_FLIGHT`] frames are in the M_CAN at once, each written with a marker so its transmit
//! event (sent and ACKed) can be matched. The echo goes out on that event. If no frame in flight is ACKed for
//! [`ACK_TIMEOUT`], the controller is restarted and those frames are dropped, without echo.
//!
//! Bus-off: recovery starts at once.

use defmt::{debug, info, warn};
use embassy_futures::select::{Either, Either4, select, select4};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use lpc54616_hal::Peri;
use lpc54616_hal::can::{
    self, BitTiming, BusState, Can, DataPhase, ExtendedId, Frame, Id, MessageRam, OperatingMode, StandardId, Tdc,
};
use lpc54616_hal::interrupt::typelevel::Binding;

/// CAN clock: the bit timings the host sends are for 60 MHz (180 MHz / 3).
pub const CAN_CLOCK_HZ: u32 = 60_000_000;
/// Frames in the M_CAN at once.
pub const MAX_IN_FLIGHT: usize = 4;
/// A frame in flight that isn't ACKed this long is dropped, with the others in flight.
pub const ACK_TIMEOUT: Duration = Duration::from_secs(1);

/// Frames waiting to be sent, per channel.
const TX_QUEUE: usize = 16;
/// Received frames and echoes waiting for the host, per channel.
const EVENT_QUEUE: usize = 64;

type Mutex = CriticalSectionRawMutex;

/// Bit timing in time quanta of the 60 MHz CAN clock.
#[derive(Copy, Clone, defmt::Format)]
pub struct Timing {
    /// Prescaler.
    pub brp: u16,
    /// Synchronization jump width.
    pub sjw: u16,
    /// Propagation + phase segment 1.
    pub tseg1: u16,
    /// Phase segment 2.
    pub tseg2: u16,
}

/// A channel's configuration.
#[derive(Copy, Clone, defmt::Format)]
pub struct Config {
    /// Arbitration phase (and whole classic frames).
    pub nominal: Timing,
    /// CAN FD data phase; `None` = classic CAN only.
    pub data: Option<Timing>,
    /// Receive only: no ACKs, no error frames, nothing sent.
    pub listen_only: bool,
    /// CAN FD frames in the non-ISO format.
    pub non_iso: bool,
}

/// What the host interface asks of a channel.
#[derive(defmt::Format)]
pub enum Ctrl {
    /// Configure (off the bus until `Start`).
    Init(Config),
    /// Go on the bus with the configuration (nothing happens without one).
    Start,
    /// Off the bus; frames not sent yet are dropped. The configuration stays.
    Reset,
    /// Drop the frames not sent yet; stays on the bus.
    Clear,
    /// Off the bus, configuration forgotten.
    Close,
    /// Counters and protocol status.
    Status,
}

/// The answer to a [`Ctrl`].
#[derive(Copy, Clone, defmt::Format)]
pub enum Response {
    /// Done.
    Done,
    /// For `Status`.
    Status(Status),
}

/// A channel's status.
#[derive(Copy, Clone, defmt::Format)]
pub struct Status {
    /// The configuration, if one is set.
    pub config: Option<Config>,
    /// On the bus.
    pub started: bool,
    /// Frames received since the configuration was set.
    pub rx: u32,
    /// Frames sent and ACKed since the configuration was set.
    pub tx: u32,
    /// The M_CAN's protocol status register (0 while not on the bus).
    pub psr: u32,
}

/// A frame to send.
pub struct TxRequest {
    /// The frame.
    pub frame: Frame,
    /// Echo it once it's ACKed.
    pub echo: bool,
}

/// Something for the host.
pub enum Event {
    /// A frame received, with its time (100 us ticks).
    Rx { frame: Frame, ts: u32 },
    /// A frame sent and ACKed (requested with `echo`), with its time (100 us ticks).
    Echo { frame: Frame, ts: u32 },
}

/// The interface between a channel task and the host interface.
pub struct Chan {
    ctrl: Channel<Mutex, Ctrl, 1>,
    response: Signal<Mutex, Response>,
    /// Frames to send.
    pub tx: Channel<Mutex, TxRequest, TX_QUEUE>,
    /// Received frames and echoes.
    pub events: Channel<Mutex, Event, EVENT_QUEUE>,
}

impl Chan {
    const fn new() -> Self {
        Self {
            ctrl: Channel::new(),
            response: Signal::new(),
            tx: Channel::new(),
            events: Channel::new(),
        }
    }

    /// Asks the channel task to do `c` and waits for the result. One caller at a time.
    pub async fn control(&self, c: Ctrl) -> Response {
        self.ctrl.send(c).await;
        self.response.wait().await
    }
}

/// The two channels: index 0 is the case's CAN1 (M_CAN0), 1 is CAN2 (M_CAN1).
pub static CHANNELS: [Chan; 2] = [Chan::new(), Chan::new()];

/// The message RAM, aligned so it can't cross a 64 KB boundary (the M_CAN addresses it with 16-bit offsets).
#[repr(C, align(4096))]
pub struct AlignedRam(pub MessageRam);
const _: () = core::assert!(core::mem::size_of::<MessageRam>() <= 4096);

impl AlignedRam {
    /// A new message RAM.
    pub const fn new() -> Self {
        Self(MessageRam::new())
    }
}

/// The 100 us timestamp of now.
pub fn timestamp() -> u32 {
    (Instant::now().as_micros() / 100) as u32
}

/// A frame from a host's request: classic (data or remote) or CAN FD. `None` if the fields don't make a frame.
pub fn make_frame(id: u32, extended: bool, rtr: bool, fd: bool, brs: bool, len: u8, data: &[u8]) -> Option<Frame> {
    let id: Id = if extended {
        ExtendedId::new(id)?.into()
    } else {
        StandardId::new(id as u16)?.into()
    };
    match (fd, rtr) {
        (true, _) => Frame::new_fd(id, &data[..len as usize], brs),
        (false, true) => Frame::new_remote(id, len),
        (false, false) => Frame::new(id, &data[..len as usize]),
    }
}

/// What the task remembers between `Can`s.
struct State {
    config: Option<Config>,
    started: bool,
    rx: u32,
    tx: u32,
}

impl State {
    fn status(&self, psr: u32) -> Status {
        Status {
            config: self.config,
            started: self.started,
            rx: self.rx,
            tx: self.tx,
            psr,
        }
    }
}

/// Why the bus loop stopped.
enum Exit {
    /// A control request that needs the `Can` dropped.
    Ctrl(Ctrl),
    /// A frame wasn't ACKed in time.
    AckTimeout,
}

/// Runs channel `idx` forever.
pub async fn run<T: can::Instance>(
    idx: usize,
    mut instance: Peri<'static, T>,
    mut tx_pin: Peri<'static, impl can::TxPin<T>>,
    mut rx_pin: Peri<'static, impl can::RxPin<T>>,
    irqs: impl Binding<T::Interrupt0, can::InterruptHandler<T>> + 'static,
    ram: &'static mut AlignedRam,
) -> ! {
    let chan = &CHANNELS[idx];
    let name = idx + 1;
    let mut st = State {
        config: None,
        started: false,
        rx: 0,
        tx: 0,
    };
    loop {
        let exit = match (st.started, st.config) {
            (true, Some(config)) => match hal_config(&config) {
                None => {
                    warn!("CAN{}: no exact bit rate for {}, not starting", name, config);
                    st.started = false;
                    continue;
                }
                Some(hal) => {
                    let can = Can::new(
                        instance.reborrow(),
                        tx_pin.reborrow(),
                        rx_pin.reborrow(),
                        irqs,
                        &mut ram.0,
                        hal,
                    );
                    match can {
                        Ok(mut can) => {
                            info!("CAN{}: on the bus", name);
                            run_bus(name, chan, &mut can, &mut st).await
                        }
                        Err(e) => {
                            warn!("CAN{}: configuration refused ({}): {}", name, e, config);
                            st.started = false;
                            continue;
                        }
                    }
                }
            },
            // Off the bus: wait for a request; frames to send are dropped.
            _ => match select(chan.ctrl.receive(), chan.tx.receive()).await {
                Either::First(c) => Exit::Ctrl(c),
                Either::Second(_) => {
                    debug!("CAN{}: not started, frame dropped", name);
                    continue;
                }
            },
        };
        // The `Can` is gone (or never was): frames in flight are lost.
        match exit {
            Exit::AckTimeout => {
                warn!(
                    "CAN{}: no ACK for {} ms, restarting; frames in flight dropped",
                    name,
                    ACK_TIMEOUT.as_millis()
                );
            }
            Exit::Ctrl(c) => {
                let r = match c {
                    Ctrl::Init(config) => {
                        info!("CAN{}: init {}", name, config);
                        st = State {
                            config: Some(config),
                            started: false,
                            rx: 0,
                            tx: 0,
                        };
                        drain(chan);
                        Response::Done
                    }
                    Ctrl::Start => {
                        st.started = st.config.is_some();
                        if !st.started {
                            warn!("CAN{}: start without init", name);
                        }
                        Response::Done
                    }
                    Ctrl::Reset => {
                        info!("CAN{}: reset", name);
                        st.started = false;
                        drain(chan);
                        Response::Done
                    }
                    Ctrl::Clear => {
                        info!("CAN{}: clear", name);
                        while chan.tx.try_receive().is_ok() {}
                        Response::Done
                    }
                    Ctrl::Close => {
                        st.started = false;
                        st.config = None;
                        drain(chan);
                        Response::Done
                    }
                    Ctrl::Status => Response::Status(st.status(0)),
                };
                chan.response.signal(r);
            }
        }
    }
}

/// Drops frames waiting to be sent and events waiting for the host.
fn drain(chan: &Chan) {
    while chan.tx.try_receive().is_ok() {}
    while chan.events.try_receive().is_ok() {}
}

/// A frame in flight.
struct InFlight {
    marker: u8,
    frame: Frame,
    echo: bool,
}

/// On the bus until a control request needs the `Can` dropped, or a frame isn't ACKed in time.
async fn run_bus<T: can::Instance>(
    name: usize,
    chan: &Chan,
    can: &mut Can<'_, T, lpc54616_hal::Async>,
    st: &mut State,
) -> Exit {
    let can::Parts {
        tx: mut can_tx,
        rx: mut can_rx,
        tx_events: mut events,
        properties: mut props,
    } = can.split();
    // Frames in the M_CAN, oldest first (transmit events come in this order).
    let mut in_flight: [Option<InFlight>; MAX_IN_FLIGHT] = Default::default();
    let mut head = 0;
    let mut count = 0;
    let mut next_marker: u8 = 0;
    // When the oldest frame in flight last made progress (was written to an empty M_CAN, or the one before it
    // was ACKed).
    let mut progress = Instant::now();

    loop {
        let room = count < MAX_IN_FLIGHT;
        let deadline = (count > 0).then(|| progress + ACK_TIMEOUT);
        let ev = select4(
            chan.ctrl.receive(),
            async {
                if room {
                    chan.tx.receive().await
                } else {
                    core::future::pending().await
                }
            },
            select(can_rx.read(), events.read()),
            select(props.wait_errors(), async {
                match deadline {
                    Some(d) => Timer::at(d).await,
                    None => core::future::pending().await,
                }
            }),
        )
        .await;

        match ev {
            Either4::First(Ctrl::Status) => {
                let psr = props.protocol_status();
                chan.response.signal(Response::Status(st.status(psr)));
            }
            Either4::First(Ctrl::Start) => chan.response.signal(Response::Done),
            Either4::First(c) => return Exit::Ctrl(c),

            Either4::Second(req) => {
                let marker = next_marker;
                next_marker = next_marker.wrapping_add(1);
                // There is room in the M_CAN's queue (16 elements, at most MAX_IN_FLIGHT used): no wait.
                match can_tx.write_marked(&req.frame, marker).await {
                    Ok(()) => {
                        if count == 0 {
                            progress = Instant::now();
                        }
                        in_flight[(head + count) % MAX_IN_FLIGHT] = Some(InFlight {
                            marker,
                            frame: req.frame,
                            echo: req.echo,
                        });
                        count += 1;
                    }
                    Err(e) => warn!("CAN{}: frame refused: {}", name, e),
                }
            }

            Either4::Third(Either::First(envelope)) => {
                st.rx = st.rx.wrapping_add(1);
                let ev = Event::Rx {
                    frame: envelope.frame,
                    ts: timestamp(),
                };
                if chan.events.try_send(ev).is_err() {
                    debug!("CAN{}: event queue full, frame lost", name);
                }
            }

            Either4::Third(Either::Second(event)) => {
                // Events come in send order: anything older than this one was lost (shouldn't happen).
                while count > 0 {
                    let f = in_flight[head].take().unwrap();
                    head = (head + 1) % MAX_IN_FLIGHT;
                    count -= 1;
                    if f.marker != event.marker {
                        warn!("CAN{}: no transmit event for marker {}", name, f.marker);
                        continue;
                    }
                    st.tx = st.tx.wrapping_add(1);
                    progress = Instant::now();
                    if f.echo {
                        let ev = Event::Echo {
                            frame: f.frame,
                            ts: timestamp(),
                        };
                        if chan.events.try_send(ev).is_err() {
                            debug!("CAN{}: event queue full, echo lost", name);
                        }
                    }
                    break;
                }
            }

            Either4::Fourth(Either::First(errors)) => {
                if errors.state_changed() {
                    let state = props.bus_state();
                    let ec = props.error_counters();
                    info!("CAN{}: {} (TEC {}, REC {})", name, state, ec.tx, ec.rx);
                    if state == BusState::BusOff {
                        props.recover();
                    }
                }
                if errors.rx_overrun() {
                    debug!("CAN{}: RX FIFO overrun", name);
                }
            }
            Either4::Fourth(Either::Second(())) => return Exit::AckTimeout,
        }
    }
}

/// The HAL configuration for `c`, if every bit rate divides the CAN clock exactly.
fn hal_config(c: &Config) -> Option<can::Config> {
    let nominal = bit_timing(&c.nominal)?;
    let mut hal = can::Config::new(CAN_CLOCK_HZ, nominal);
    if let Some(d) = &c.data {
        let timing = bit_timing(d)?;
        // Transmitter delay compensation: only possible with a data prescaler of 1 or 2 (ISO 11898-1), where it's
        // also needed (fast data phases). Offset = the sample point, in CAN clock periods.
        let offset = d.brp as u32 * (1 + d.tseg1 as u32);
        let tdc = (d.brp <= 2 && offset <= 127).then_some(Tdc {
            offset: offset as u8,
            filter_window: 0,
        });
        hal.data_phase = Some(DataPhase {
            timing,
            bit_rate_switching: true,
            tdc,
        });
    }
    hal.mode = if c.listen_only {
        OperatingMode::BusMonitoring
    } else {
        OperatingMode::Normal
    };
    hal.non_iso = c.non_iso;
    Some(hal)
}

fn bit_timing(t: &Timing) -> Option<BitTiming> {
    let div = t.brp as u32 * (1 + t.tseg1 as u32 + t.tseg2 as u32);
    if !CAN_CLOCK_HZ.is_multiple_of(div) {
        return None;
    }
    let byte = |v: u16| u8::try_from(v).ok();
    Some(BitTiming::new(
        CAN_CLOCK_HZ / div,
        byte(t.tseg1)?,
        byte(t.tseg2)?,
        byte(t.sjw)?,
    ))
}

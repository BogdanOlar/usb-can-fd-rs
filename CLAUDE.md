# usb-can-fd-rs: context for working on this repo

Firmware for the **Waveshare USB-CAN-FD-B**, a dual-channel isolated USB to CAN FD adapter built around an NXP
**LPC54616J512BD100** (Cortex-M4F, LQFP100, 512 KB flash). Written in Rust with Embassy, on
[`lpc54616-hal`](https://crates.io/crates/lpc54616-hal). The adapter becomes a `gs_usb` device (the candleLight
protocol), so the mainline Linux driver binds to it, and Windows/macOS software that speaks `gs_usb` over
WinUSB/libusb finds it too. The README is the user-facing documentation; this file is for working on the code.

## Goals

In order of priority:

1. **Throughput.** At least the stock firmware's, and the CAN bus's limit wherever the host allows it.
2. **Tell the host what really happened on the bus.** A CAN tool is only useful if the user can trust what it
   reports:
   - whether a frame it sent was **ACKed**, or was dropped and why (no ACK in time, bus-off, a failed one-shot
     attempt). An ACK means at least one node received the frame without errors, not that the node it was meant
     for did: call it "ACKed", never "delivered";
   - the **bus state** and when it changes (error active, warning, passive, bus-off, restarted), with the **error
     counters** (TEC, REC);
   - **protocol errors** as they happen (stuff, form, ACK, bit 0, bit 1, CRC);
   - **lost received frames** (a FIFO or queue was full);
   - **when** each frame was received (microsecond timestamps).
3. **Linux hosts through the mainline `gs_usb` driver**, nothing out of tree.
4. **Windows and macOS software that speaks `gs_usb` directly** (python-can's `gs_usb` interface, candleLight's
   `candle_api` as used by cangaroo): no kernel driver in between, so they see the firmware's frames as they are.

## Rules

- **This repo is meant to be public.** Write code, comments, docs and commit messages for that.
- **Never write the EEPROM.** It holds the adapter's serial number, which can't be restored. The firmware reads it
  only through the HAL's read-only `eeprom` driver (`src/serial_number.rs`). No command, debug path or test may
  write it, nor touch the image's ECRP word.
- Describe Waveshare's own protocol (the `wscanfd` interface) only as far as this firmware implements it; nothing
  about how their firmware or software works inside.
- No "Waveshare" in the names this project chooses (USB strings, crate, files): it's an independent project. Naming
  the board it runs on, as a fact, is fine.
- Plan only with host software as it exists: mainline `gs_usb` as it is, no driver patches, no protocol extensions
  from other firmwares that the mainline driver doesn't know.
- A HAL bug is fixed in the HAL, a register problem in the PAC (`lpc54616-pac`); never work around either one here.
  To test a HAL change before it's published, use a temporary `[patch.crates-io]` to a local checkout.

## Code

| Path | What |
|---|---|
| `src/main.rs` | Clocks (180 MHz from the 12 MHz crystal; 160 MHz with `gs-usb-cangaroo-compat`), the LED task, the serial number, one task per CAN channel, the host interface. |
| `src/can_chan.rs` | One task per CAN channel, shared by both host interfaces (below). |
| `src/gs_usb/mod.rs` | The `gs_usb` USB device: control requests, the OUT task, the IN task, the echo store. |
| `src/gs_usb/proto.rs` | The `gs_usb` protocol: requests, replies, frames both ways, error frames. No hardware access; host tests. |
| `src/wscanfd/mod.rs`, `proto.rs` | The `wscanfd` interface (an out-of-tree Linux driver; the protocol of the stock firmware, as far as that driver uses it). |
| `src/leds.rs` | The four LEDs. |
| `src/dfu.rs`, `src/rom_isp.rs` | Firmware updates over USB: a DFU runtime interface that hands over to the boot ROM's DFU or drive mode. |
| `src/serial_number.rs` | The serial number from the EEPROM (read-only). |
| `src/version.rs`, `build.rs` | The version (from Cargo.toml) and `git describe` of the build. |
| `src/prof.rs` | Profiling (feature `prof`). |
| `tools/scripts/gs_usb_test.py` | Board tests and the benchmark through Linux's `gs_usb` (needs root). |
| `tools/flasher/` | `usb-can-fd-rs-flasher`, a host tool (nusb): installs, updates, backs up or restores the firmware through the boot ROM's drive mode, from any state (stock included). Its own crate, built for the host. |
| `tools/scripts/build-images.sh` | Builds the three release images (`gs-usb`, `gs-usb-cangaroo-compat`, `wscanfd`) as raw binaries into `target/images/`. |
| `.github/workflows/` | CI (every configuration, clippy, host tests, the flasher on three OSes); a version tag `vX.Y.Z` makes a draft release with the images, the flasher binaries and `SHA256SUMS`. |
| `tools/scripts/dfu-update.sh` | Builds and writes a firmware over USB with `dfu-util`. |
| `tools/udev/70-usb-can-fd-rs.rules` | User access to the adapter and to the boot ROM's DFU mode. |

### Features

One host interface per build; the build fails with a message on zero or two.

| Feature | |
|---|---|
| `gs-usb` (default) | `gs_usb`, USB ID 1d50:606f (candleLight's; `gs_usb` binds to it on every kernel). |
| `gs-usb-cangaroo-compat` | `gs-usb` for cangaroo: CPU 160 MHz, CAN clock 80 MHz, no `GET_STATE` (see "cangaroo"). |
| `wscanfd` | `wscanfd`, USB ID 04d8:0053. Build with `--no-default-features --features wscanfd`. |
| `prof` | With any of the above: CPU time per task and interrupt, logged once a second. |

### `can_chan`: the channel tasks

Each task owns its M_CAN: it builds a `Can` when the channel starts and drops it to stop or reconfigure (the HAL
changes configuration only that way). The host interface talks to it through `CHANNELS[i]`:
- `control()` (init, start, reset, clear, close, status; waits for the result) and `post()` (the same without
  waiting, for `embassy-usb`'s synchronous control handler); `bus_status()` (state, TEC, REC: a snapshot the task
  keeps current) and `take_lost()` (received frames lost since the last call);
- `tx`: `TxRequest { frame, tag }`, 16 deep. While it's full the interface stops reading USB, so the host gets NAKs
  and nothing is dropped. The tag is opaque (the `gs_usb` `echo_id`; `wscanfd` uses `Some(0)`); no tag, no echo;
- `events`, 64 deep: `Rx`, `Echo`, `Dropped` (tag and reason: ACK timeout, bus-off, failed), `State` (with TEC/REC)
  and `BusError` (protocol errors per phase, only when asked for). Each has a 32-bit `Timestamp` in the
  interface's unit (microseconds for `gs-usb`, 100 us for `wscanfd`), taken when the frame is read from the FIFO or
  the outcome arrives. Received frames and bus errors leave the last 16 places free (`EVENT_RESERVE`) and are
  counted as lost when only those are left; echoes and drop reports may use them and wait if even those are full,
  since the host waits for them;
- `mark_activity()` / `mark_trouble()`: flags for the LEDs, one store each.

Sending: at most 4 frames in the M_CAN at once (`InFlightList`, a ring of slots: a resolved frame leaves an empty
slot until it reaches the front, so nothing moves). Each is written with a marker; the HAL's `read_outcome` gives
its transmit event (sent and ACKed: the echo) or tells it was never sent (cancelled, or failed in one-shot mode).
- **ACK timeout:** no progress for 1 s: all frames in flight are cancelled and reported dropped; the controller
  stays on the bus.
- **Bus-off:** reported, frames in flight cancelled at once (each reported dropped), recovery after 100 ms
  (`BUS_OFF_DELAY`, so a broken bus isn't hammered); the M_CAN then waits 129 x 11 recessive bits by itself.
- Errors recorded before a transmit outcome are reported before it, so the order matches the bus.
- Echoes and drop reports carry `Sent`, not the frame: the whole frame for `wscanfd` (its records hold it), only the
  FD flag for `gs-usb` (the echo store has the frame). The frame in the event costs ~8 % wherever the CPU is the
  limit.

## The `gs_usb` interface

The protocol has no formal specification: Linux's `drivers/net/can/usb/gs_usb.c` defines it; candleLight_fw and
CANnectivity are the usual device-side references. Little endian throughout.

**USB:** VID:PID 1d50:606f; manufacturer "usb-can-fd-rs", product "usb-can-fd-rs gs_usb", the EEPROM serial number
as the serial string (udev can tell adapters apart). The strings must not be "LinkLayer Labs" / "CANtact Pro": the
driver treats those as a CANtact Pro. Interface 0 (vendor class) with bulk **0x81 IN and 0x02 OUT**, shared by both
channels (each frame carries its channel). The endpoint numbers are fixed by python-can's `gs_usb` and by Linux up
to 6.12; from 6.13 the driver takes the first bulk pair. Interface 1 is the DFU runtime interface. bcdDevice is the
crate version (1.2.3 = 0x0123; checked at compile time). Channel 0 is the case's CAN1, channel 1 CAN2.

**Windows:** an MS OS 2.0 descriptor set (BOS platform capability, vendor request 0x20 to the device) makes Windows
8.1+ bind WinUSB by itself: interface 0 with candleLight's device interface GUID
`{c15b4308-04d3-11e6-b3ea-6057189e6443}` (`candle_api` looks devices up by it), interface 1 with its own.

**Control requests** (vendor, to the interface; `wValue` = channel where it applies; replies must have the exact
size, the driver refuses short ones):
- at probe: `HOST_FORMAT` (`wValue` 1), `DEVICE_CONFIG` (`wValue` 1; channel count - 1, sw version 2: the driver
  keeps `IDENTIFY` only above 1), then per channel `BT_CONST` and `BT_CONST_EXT` (features, CAN clock, limits);
- at `ip link set up`: `BITTIMING`, `DATA_BITTIMING` (FD), then `MODE` start with flags; at `down`: `MODE` reset;
- any time: `GET_STATE` (state, REC, TEC: in that order), `TIMESTAMP` (the 32-bit microsecond clock), `IDENTIFY`
  (request 7, 4 bytes, 1 on / 0 off: `ethtool -p canN`).

**Features reported:** listen-only, loopback, one-shot, hardware timestamps, identify, FD, the LPC546xx quirk
(bit 9), `BT_CONST_EXT`, bus-error reporting, `GET_STATE`. Nothing above bit 13: candleLight's newer bits
(filters, TDC, host-triggered bus-off recovery) are unknown to mainline, and another fork uses bits 14..16
differently. Not reported: triple sampling (the M_CAN has none), termination (switches on the board), user ID, pad
packets.
- **Loopback:** `loopback on` = external loopback (frames also go on the bus); with `listen-only on` too = internal
  loopback (Linux then refuses to send, EACCES, so only external loopback is usable through `gs_usb`).
- **One-shot:** automatic retransmission off for the controller (CCCR.DAR), which is what the per-channel mode asks.

**Bit timing:** CAN clock 60 MHz (80 MHz with `gs-usb-cangaroo-compat`). The host sends prescaler and segments;
the kernel computes them for any bit rate within the reported limits. TSEG1 = `prop_seg` + `phase_seg1`. Limits from
Bosch's M_CAN user manual (each field holds the value minus one, and 0 is forbidden in NTSEG1, NTSEG2, DTSEG2):

| | BRP | TSEG1 | TSEG2 | SJW |
|---|---|---|---|---|
| Nominal | 1..512 | 2..256 | 2..128 | 1..128 |
| Data | 1..32 (1..2 with TDC) | 1..32 | 2..16 | 1..16 |

NXP's UM10912 (rev. 2.4) contradicts itself on the data phase and allows 0 everywhere: follow Bosch. candleLight
reports 1 for the three minimums of 2. The HAL's `can::{NOMINAL_LIMITS, DATA_LIMITS}` hold these values. Transmitter
delay compensation is on when the data prescaler is 1 or 2 (offset = the data sample point).

**Frames:** a 12-byte header (`echo_id`, `can_id` with Linux's EFF/RTR/ERR flags, DLC, channel, flags: overflow,
FD, BRS, ESI), 8 or 64 data bytes, then the 32-bit timestamp when hardware timestamps are on (the driver turns them
on whenever the device reports them, and reads the timestamp at a fixed offset, echoes included).
- From the host: 20 or 76 bytes, 21 or 77 with the LPC546xx quirk byte; in FD mode every frame comes at the FD size.
  Extra bytes are ignored. `echo_id` 0..9: at most 10 frames in flight per channel.
- To the host: one frame per transfer (the driver's IN buffers are 80 bytes). `echo_id` `0xFFFFFFFF` for a received
  frame, the frame's own for its echo. An echo must carry its frame's FD flag (the driver finds the timestamp by
  it), and carries the frame as the host sent it (python-can builds its `is_rx=False` message from the echo). The
  echo store keeps 16 frames per channel and matches equal `echo_id`s oldest first (python-can sends every frame
  with `echo_id` 0); beyond that, echoes come without the frame.

**What the host learns (goal 2):**

| | How |
|---|---|
| Sent and ACKed | The echo, after the TX event (not when the frame enters the controller, as candleLight does). |
| Dropped | An error frame, then the echo (which frees the host's slot): `TX_TIMEOUT \| ACK` (ACK timeout), `TX_TIMEOUT` (bus-off, failed one-shot), each with `CNT`. **Limit of `gs_usb`:** the driver still counts the frame as sent and returns it to the socket as sent; the error frame is the only report. |
| Bus state | Error frames `CRTL` (+ `CNT`): TX/RX warning or passive by the counter that reached the state, `CRTL_ACTIVE` on return; `BUSOFF` once (the driver counts every `BUSOFF` frame as another bus-off, so drops after it don't carry the flag); `RESTARTED` after recovery. |
| TEC, REC | In every error frame (`CNT`), and `GET_STATE`. |
| Protocol errors | With `berr-reporting on`: `PROT \| BUSERROR` (+ `CNT`), type and location, `ACK`, `PROT_TX` when sending. No field for nominal vs data phase: both go in one frame. Sent after the received frames already waiting. One per retransmission when nobody ACKs (~7100/s at 1 Mbit/s), as candleLight; dropped first when the event queue is short of room. |
| Lost frames | The overflow flag on the next frame (M_CAN FIFO overrun or our event queue full); the driver makes an RX-overflow error frame of it. No count. |
| Timestamps | The 1 MHz time-driver clock, read when the frame is taken from the FIFO: jitter of the task latency (tens of us). M_CAN hardware timestamps would need HAL work. |

The driver has no restart request: `ip link … restart` and `restart-ms` don't work, and the bus-off recovery above
is the only one.

**USB.15** (chip erratum: after an OUT whose length is 4 more than a multiple of 8, the next IN can lose its first
byte): every `gs_usb` frame from the host has such a length (20, 76). The LPC546xx quirk bit (mainline since 5.17)
makes the host add a byte. The HAL's workaround (`usb::Config.usb15`, `HoldAndSkip`) stays on for older kernels,
host software that ignores the bit, and control transfers such as the 20-byte bit timing request;
`usb::usb15_stats().skips_too_late` must stay 0.

### cangaroo

**On Linux, cangaroo doesn't talk to the device:** its CandleAPI backend is built for Windows only
(`src.pro`: `win32:include(…CandleApiDriver.pri)`); on Linux it uses SocketCAN, so the default build works, the kernel
computes the bit timings, and `GET_STATE` comes from the driver. Its interfaces must be up: either its "Configured by
OS" box is unticked per channel (it's ticked by default when not run as root; cangaroo then runs `ip link` through
`pkexec` at start), or the user brings them up. With the box ticked and the interface down, every send fails with
"Network is down" (seen 5 Dec 2026). Its choices at 60 MHz, through the kernel's `can_calc_bittiming` with our
limits: every nominal rate (10k..1M) at every sample point it offers (50..87.5 %); data 500k..5M (5M lands at 75 %
instead of 80 %); **8M fails** (6.2 % bit rate error, over the kernel's 5 %). Checked on the board: 500k at 87.5 %.
The README lists the settings for users.

**On Windows**, cangaroo's CandleAPI backend takes bit timings from built-in tables per CAN clock (16, 48, 80, 125, 160, 170 MHz in
the maintained fork) and never enables its custom bit rate options for these devices: at 60 MHz it lists no bit
rates. Hence `gs-usb-cangaroo-compat` (80 MHz CAN clock from a 160 MHz CPU, ~11 % less CPU; cangaroo's 80 MHz
timings are all within our limits). cangaroo 0.7.2 also crashes when a trace is stopped: its GUI thread polls
`GET_STATE` without a lock against the device being closed. So that build doesn't report `GET_STATE` (the request
is still answered); TEC/REC then show only in error frames, and `gs_usb_test.py`'s `GET_STATE` checks fail there.
The real fix belongs in cangaroo (a 60 MHz table, or timings from `BT_CONST`). python-can computes timings from the
reported clock and isn't affected.

## The `wscanfd` interface

For the out-of-tree Linux driver `wscanfd`, which speaks the stock firmware's protocol; a stepping stone before
`gs_usb`, kept working. Only the commands that driver (and its Python library) uses: handshake, device info, InitCAN,
StartCAN, Transmit, ResetCAN, filter (accept-all only), ClearBuffer, GetStatus, GetPara, close.
- USB ID 04d8:0053, interface 0, bulk 0x01 OUT (commands and frames), 0x81 IN (replies), 0x82/0x83 IN (CAN1/CAN2
  received frames and echoes; as many whole records per transfer as fit in 511 bytes, armed only when there are
  records, so idle endpoints NAK). Interface 1: DFU.
- InitCAN's bit timing is prescaler and segments for the 60 MHz CAN clock. Firmware version reported: 0x0300 (the
  driver turns on its echo mode from 0x0213). Echoes come on the ACK, as with `gs_usb`.
- Not in this protocol: dropped-frame reports, state changes, bus errors (the events are skipped).
- `wscanfd`'s driver binds interface 0 only, so the DFU interface is safe there too.

## Hardware

- **Clocks:** main clock from the 12 MHz crystal through the PLL, `CORE_HZ`; the CAN clock is `CORE_HZ` divided by
  a whole number (`can_chan::CAN_CLOCK_HZ`); USB's 48 MHz from the USB PLL (asserted at compile time).
- **CAN:** the case's CAN1 is M_CAN0 (TX PIO1_2, RX PIO1_3), CAN2 is M_CAN1 (TX PIO0_1, RX PIO0_0). Each `MessageRam`
  must not cross a 64 KB boundary (`AlignedRam`).
- **LEDs:** each is a red and a blue LED in anti-parallel between two GPIOs: A high and B low = red, A low and B high
  = blue, both low = off.

  | LED | Pin A (high = red) | Pin B (high = blue) |
  |---|---|---|
  | PWR | PIO1_12 | PIO1_26 |
  | CAN1 | PIO1_24 | PIO0_7 |
  | CAN2 | PIO0_8 | PIO1_29 |
  | SYS | PIO1_22 | PIO1_23 |

  PIO1_5 and PIO1_6 are driven low as the stock firmware does (not LEDs; use unknown). PIO0_8 is also SWO, so SWO
  trace isn't available. What the LEDs show is in `src/leds.rs` and the README: lamp test, PWR red, SYS = USB state
  (red during a DFU hand-over: the boot ROM leaves the pins alone), CAN1/CAN2 = bus state with traffic flicker, red
  flashes on problems, identify.
- **Serial number:** in the EEPROM, read-only (see "Rules").

### Firmware updates over USB

The boot ROM's IAP command 57 (`ReinvokeISP`), ISP type 9 (USB1) with byte 0 = `0xAA`, starts the ROM's USB DFU mode
on our port (UM10912 rev. 2.4, ch. 3 and 5); the image's ECRP (`0xFFFFFFFF`) allows it. `src/rom_isp.rs` turns
interrupts off, clears every NVIC line, holds both M_CANs in reset (off the bus), soft-disconnects USB and calls it.
The ROM then enumerates as **1fc9:001e** (DFU 1.1, alt 0 "FLASH", alt 1 "RAM", 512-byte transfers); `dfu-util -a 0
-D firmware.bin` writes the flash from address 0 (the binary from `rust-objcopy -O binary` already has the vector
checksum and ECRP), and the ROM starts the new image by itself. The firmware's DFU runtime interface (`src/dfu.rs`,
interface 1, "usb-can-fd-rs DFU <version> <build> (<commit>)", from which the flasher reads the build) does `DFU_DETACH` -> LEDs -> 50 ms -> ROM. `tools/scripts/dfu-update.sh`
finds the adapter by any of its IDs (1d50:606f, 04d8:0053, 1fc9:001e), so any build replaces any other.
- **Drive mode:** the same IAP call with any other byte 0 starts the ROM's USB mass storage mode instead:
  **1fc9:001c** "LPC MCU IFLASH", a FAT drive labelled `CRP DISABLD` holding the flash as `firmware.bin` (528 384
  bytes: the flash and 4 KB of zeros). Deleting the file erases the whole flash; copying an image there writes it
  from address 0 (zero-padded to 512 bytes); writing over the file in place works too. The new image starts at the
  next power-up (replug). No driver needed on Linux, Windows or macOS. If the flash is erased and the adapter
  unplugged before an image is written, the ROM no longer offers USB: recovery needs SWD.
  Our firmware enters it on a vendor request to the DFU interface: `bmRequestType` 0x41, `bRequest` 1
  (`dfu::ENTER_DRIVE`), `wValue` 0, `wIndex` 1, no data (`dfu-util` can't send it). The stock firmware has its own
  command for the same mode (0x8006); it's unreliable there (sometimes the adapter hangs in the ROM: replug, retry).
- `embassy-usb` panics if a string descriptor doesn't fit the control buffer: it's 256 bytes in both builds, checked
  at compile time against `dfu::CONTROL_BUF_MIN`.
- `embassy-usb` allows 4 handlers per device: `gs-usb` uses 3 (control, DFU, LED state), `wscanfd` 2.

## Performance

Both CAN ports wired together, nothing else on the bus. Bus limits: ~8000 frames/s in all for classic 8-byte
standard-ID frames at 1 Mbit/s (~7100 with extended IDs), ~5900 one way for FD 64-byte frames at 1/5 Mbit/s with
BRS.

`sudo python3 tools/scripts/gs_usb_test.py bench`: 3 runs, medians; a run that loses frames or reports errors is a
failure, not a number. Latest (received frames read in place, 7 Dec 2026):

| Case | Frames/s |
|---|---|
| Burst, classic 8 B extended IDs 1M, can0→can1 / can1→can0 | 7106 / 7109 |
| Burst, FD 64 B BRS 1M/5M, can0→can1 / can1→can0 | 5882 / 5885 |
| Burst, both ways at once (each), classic / FD | 3555 / 2943 |
| Window (frames waiting for their echo) 1 / 2 / 4 / 8 / 10, classic 8 B ID 0x100 1M | 3851 / 7648 / 7990 / 8031 / 8031 |

Every burst is at the bus limit; so are windows 4 and up. Window 1 is latency: every round trip includes the
frame's ~120 us on the bus, since the echo waits for the ACK (goal 2). `burststd` (4000 standard-ID frames each way)
and `burstboth` test the CPU-bound case, also at the bus limit now.

What was learned getting there:
- The firmware was CPU-bound at ~7200 frames/s: no single hot spot, but `memcpy` (~22 % of samples), queue locks
  and critical sections (~15 %), executor and `select` overhead. A 76-byte `Frame` was copied ~14 times on its way.
  Fixes: echoes without the frame (`Sent`), 32-bit timestamps instead of `Instant`, and waiting with
  `poll_ready_to_receive` then `try_receive` instead of taking items through a `select`'s result (each layer of
  `select` moved the item again).
- Received frames are read in place (the HAL's `CanRx::poll_ready`, then `try_read_with`): the event is built from
  the M_CAN's message RAM, only the received bytes are read, and nothing moves through the `select`s. With `prof`:
  the channel tasks went from ~60 to ~55 us per frame on the bus, all CPU from ~132 to ~128 us; `burststd` 3 to 7 %
  more frames/s.
- Never keep large values alive across an `.await` in a hot loop; `try_send` first, await only when full.
- Flash layout moves results by a few percent (wait states, prefetch): time each change, run the benchmark 3 times,
  and compare only builds with the same features (`prof` costs ~8 %).
- The host isn't the limit: the xHCI re-polls a NAKing bulk IN every ~3 us.
- Candidates if more is needed: one lock per queued event (`Chan::push` takes two), splitting the channel task
  (each `select4` poll costs 1000-2000 cycles), the `gs_usb` IN task (~52 us per frame with `prof`, now the largest share), hot code in
  SRAMX (no wait states; needs our own `memory.x`; deferred until the firmware is feature-complete).

## Workflow

- **Build:** `cargo build --release` and `cargo clippy --release` free of warnings for every configuration: default,
  `--features prof`, `--features gs-usb-cangaroo-compat`, `--no-default-features --features wscanfd`, and `wscanfd`
  with `prof`. `cargo fmt` (see `rustfmt.toml`).
- **Host tests** (protocol code only):
  `rustc --edition 2024 --test src/gs_usb/proto.rs -o target/gs-usb-proto-test && target/gs-usb-proto-test` and
  `rustc --edition 2024 --test src/wscanfd/proto.rs -o target/proto-test && target/proto-test`.
- **Board tests:** `sudo python3 tools/scripts/gs_usb_test.py [test ...]`: `roundtrip timestamps noack oneshot loopback
  listenonly buserror burst` by default; `bench`, `window`, `burststd`, `burstboth` on request. Ports wired
  together, `gs-usb` build flashed.
- **Run:** `cargo run --release` flashes with probe-rs (SWD) and shows the defmt log over RTT. Without a probe:
  `tools/scripts/dfu-update.sh [cargo options]`.
- **Profiling:** feature `prof`: CPU time and polls per task, idle time, time per interrupt, once a second while the
  CAN channels are busy. With `PC_SAMPLING = true` in `src/prof.rs`, SysTick samples PC/LR at ~8 kHz and logs them
  once (`pcs …` lines; map with `addr2line -e <elf> -f -i -C`).
- **Release:** bump `version` in Cargo.toml, commit, tag `vX.Y.Z` (the workflow checks they match) and push the tag; then
  check and publish the draft release.
- **Commits:** short imperative messages, optionally prefixed with the area (`USB: …`, `Proto: …`).

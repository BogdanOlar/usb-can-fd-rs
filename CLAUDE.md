# usb-can-fd-rs: context for working on this repo

Firmware for the **Waveshare USB-CAN-FD-B**, a dual-channel isolated USB to CAN FD adapter built around an NXP
**LPC54616J512BD100** (Cortex-M4F, LQFP100). Written in Rust with Embassy, on our own HAL. The host side is Linux:
the mainline `gs_usb` driver, reached by way of the `wscanfd` driver (see "Host interfaces").

## Goals

In order of priority:

1. **More throughput than the stock firmware.** First match it, then beat it (numbers in "Performance").
2. **Tell the host what really happened on the bus.** A CAN tool is only useful if the user can trust what it
   reports. The host should be able to tell:
   - whether a frame it sent was **ACKed**, or was dropped, and why: nobody ACKed it in time, the controller went
     bus-off, the channel was reset or its queue cleared. An ACK means at least one node received the frame without
     errors, not that the node it was meant for did: it's the strongest guarantee CAN gives, so report it, but call
     it "ACKed", never "delivered";
   - the **bus state** and when it changes: error active, error warning, error passive, bus-off, recovered;
   - the **error counters** (TEC, REC);
   - **protocol errors** as they happen, for the nominal and the data phase: stuff, form, ACK, bit 0, bit 1, CRC;
   - **lost frames:** received frames dropped because a FIFO or queue was full, on the adapter or in the
     controller;
   - **when** each frame was received: accurate timestamps (see "Timestamps").
3. **Work with Linux hosts** through the mainline `gs_usb` driver, so users need nothing out of tree. On the way
   there, the `wscanfd` driver (see "Host interfaces").
4. **Work with Windows (and macOS) host software** that speaks `gs_usb` to the device directly, over WinUSB or
   libusb (added 5 Dec 2026, user; below goals 1-3): e.g. python-can's `gs_usb` interface, the candleLight project's
   `candle_api`/`candle.dll` (cangaroo on Windows). These have no kernel driver in between, so they see what the
   firmware sends as it is. Known so far:
   - echoes must carry the sent frame (ID, DLC, flags, data): python-can turns each echo into a `can.Message` with
     `is_rx=False` from the echo's own fields. Done 5 Dec 2026 (`EchoStore` in `gs_usb`); the Linux driver ignores
     them. python-can's `gs_usb` sends every frame with `echo_id` 0 and doesn't wait for echoes, so the store
     matches equal IDs oldest first and has room for 16 per channel (more: their echoes come without the frame);
   - endpoints **0x81 IN and 0x02 OUT**, as candleLight (5 Dec 2026; was 0x01 OUT): python-can's `gs_usb` package
     hardcodes them, and so does Linux's `gs_usb` **up to 6.12** (`GS_USB_ENDPOINT_IN 1`, `GS_USB_ENDPOINT_OUT 2`;
     from 6.13 it takes the first bulk IN and OUT). With 0x01, every kernel up to 6.12 LTS couldn't send;
     `candle_api` takes whichever bulk pipes the interface has;
   - Windows binds WinUSB by itself through an **MS OS 2.0 descriptor set** (5 Dec 2026; BOS platform capability,
     vendor request 0x20 to the device, index 7): compatible ID `WINUSB` and candleLight's device interface GUID
     `{c15b4308-04d3-11e6-b3ea-6057189e6443}`, which `candle_api` looks devices up by. Windows 8.1 and later;
     candleLight_fw uses MS OS 1.0 descriptors (string 0xEE) instead, which also cover Windows 7. Checked on the
     board from Linux (5 Dec 2026): bcdUSB 2.10, BOS with the platform capability, the 162-byte set read back with
     `WINUSB` and the GUID; `gs_usb_test.py` 31/31 with OUT on 0x02, bursts unchanged. Not tested on Windows yet
     (no Windows machine here), nor on a kernel up to 6.12. Win10 VM (5 Dec 2026): cangaroo lists the device as a
     CandleAPI device;
   - **cangaroo can't set a bit rate on this device:** its CandleAPI driver picks timings from built-in tables, one
     per CAN clock. The maintained fork (Schildkroet/CANgaroo, the one tested, with both channels and FD) has
     16, 48, 80 (CANnectivity), 125, 160 and 170 MHz, not our 60 MHz: no bit rates listed, the channel never starts
     (it crashed when starting the trace, 5 Dec 2026). Its "custom bitrate" options are never enabled for CandleAPI
     devices (`CandleApiInterface::getCapabilities` doesn't set them), so nothing the firmware reports turns them
     on. 80 MHz would need a 160 MHz main clock (~11 % less CPU); 48 MHz isn't reachable from 180 MHz and has no
     5 Mbit/s data phase. The real fix belongs in cangaroo (a 60 MHz table, or timings computed from `BT_CONST`).
     Meanwhile (user, 5 Dec 2026): **feature `gs-usb-cangaroo-compat`** (named by the user), off by default; it
     turns on `gs-usb`. CPU at 160 MHz, CAN clock 80 MHz (`CORE_HZ`, `can_chan::CAN_CLOCK_HZ`); the fork's 80 MHz
     timings (nominal and data) are all within our limits. Build with
     `cargo run --release --features gs-usb-cangaroo-compat`. Tested 5 Dec 2026: cangaroo (Win10 VM) lists bit
     rates and traces. `gs_usb_test.py` 31/31 at 160 MHz (before `GET_STATE` was left out, below), bursts
     unchanged (bus-limited); the CPU-bound window test not measured at 160 MHz.
     python-can computes the timing from the reported clock, so it isn't affected.
   - **cangaroo 0.7.2 crashed when the trace was stopped**, also with no traffic: access violation in its own
     `candle_usb_control` (offset 0x13241d of the release build, disassembled 5 Dec 2026), a control request on a
     device already closed and freed: its GUI thread's `GET_STATE` poll, which isn't locked against closing
     (confirmed 5 Dec 2026: without `GET_STATE` it no longer crashes). So `gs-usb-cangaroo-compat` also leaves
     `GET_STATE` out of the features (the request is still answered): no TEC/REC in `ip -details -statistics` with
     that build, and `gs_usb_test.py`'s `GET_STATE` checks (TEC/REC) are expected to fail there (not run yet). Not
     reported to cangaroo (user's call, 5 Dec 2026).

## Host interfaces

One per build, chosen by a crate feature; `build` fails with a message on zero or two.

| Feature | Host driver | State |
|---|---|---|
| `gs-usb` (default) | `gs_usb`, in mainline Linux, USB ID 1d50:606f | **the target**; works, being tested (milestone 6) |
| `wscanfd` | `wscanfd` (the user's own, out of tree), USB ID 04d8:0053 | a stepping stone; works |

`gs-usb` became the default on 5 Dec 2026 (user), once it worked: build `wscanfd` with
`--no-default-features --features wscanfd`.

- **`wscanfd`** is a stepping stone: its driver exists and works with today's protocol, so the CAN, USB and
  throughput work can be tested end to end before the `gs_usb` protocol is written. Everything below the protocol
  (channel tasks, queues, echo on TX event, timeouts, the USB side) carries over to `gs-usb`. Its protocol may change where goal 1 needs it, with `wscanfd` changing
  alongside. Goal 2 goes only as far as the protocol carries it today (echo on ACK, GetStatus), plus small additions
  if they're cheap.
- **`gs-usb`** is the interface that matters, and where goal 2 happens. SocketCAN already defines most of it, and `gs_usb` passes it through: TX
  echo when a frame was sent, bus-state changes (warning, passive, bus-off, restart) as error frames, protocol
  errors through bus-error reporting, TEC/REC (`ip -details -statistics`), CAN FD and hardware timestamps. Users
  need no out-of-tree driver, and every SocketCAN tool (`candump`, `cangen`, …) sees the errors. It also keeps
  Waveshare's protocol out of the hard parts of this repo.
  - USB ID **1d50:606f**, candleLight's, as many gs_usb-compatible firmwares use (user, 4 Dec 2026): `gs_usb`
    binds to it on every kernel, nothing to set up on the host.
  - The protocol has no formal specification: Linux's `drivers/net/can/usb/gs_usb.c` defines it, and the
    candleLight firmware (`candleLight_fw`) is the usual reference device. Another LPC54616 device speaks it: the
    CANtact Pro (LinkLayer Labs).

### What `gs_usb` covers (read in mainline `gs_usb.c` and `can/error.h`, 4 Dec 2026)

| Goal 2 item | Through `gs_usb` |
|---|---|
| Sent frame ACKed | **Yes.** Echo after the TX event; the driver counts `tx_packets` and returns the frame to the sending socket. With hardware timestamps the echo carries the transmit time. |
| Sent frame dropped, and why | **No (main gap).** An echo has no failure flag: every echo counts as sent. Not echoing leaks the slot until the interface restarts, and there are only 10 per channel (`GS_MAX_TX_URBS`). |
| Bus state, restarts | **Yes:** error frames (`CAN_ERR_CRTL_*`, `CAN_ERR_BUSOFF`, `CAN_ERR_RESTARTED`, sent as classic frames); the driver also updates the interface state and statistics. |
| TEC, REC | **Yes:** in error frames (`CAN_ERR_CNT`), and on request (`GS_USB_BREQ_GET_STATE`, feature `GET_STATE`). |
| Protocol errors | **Yes**, with bus-error reporting on (`BERR_REPORTING`): bit, form, stuff, bit 0/1, ACK, CRC location, and whether it happened while sending (`CAN_ERR_PROT_TX`). **Gap:** no field for nominal vs data phase. |
| Lost received frames | **Partly:** one overflow flag (`GS_CAN_FLAG_OVERFLOW`) becomes an RX-overflow error frame; no count, no "where". |
| Receive timestamps | **Yes:** 32-bit microseconds (`HW_TIMESTAMP`), extended to 64 bits by the driver. |

- **No host-triggered restart:** the driver has no `do_set_mode`, so `ip link … restart` and `restart-ms` don't
  work. Bus-off recovery is the firmware's policy (recover, then send `CAN_ERR_RESTARTED`): see the plan below.
- **Dropped frames:** send an error frame naming the cause (`CAN_ERR_TX_TIMEOUT`, with `CAN_ERR_ACK` for an ACK
  timeout) just before the frame's echo. Not `CAN_ERR_BUSOFF`: the driver counts every frame with it as another
  bus-off, so bus-off is reported once and the drops follow it (see "Bus-off policy" below). Applications that read error frames get the reason, but the driver counts the frame as sent (and
  hands it back to the sending socket as if it had been): a permanent limit of this interface, to document.
- **We plan only with what exists** (user, 5 Dec 2026): mainline `gs_usb` as it is, no upstream patches, no
  extensions from other firmwares that the driver doesn't know. Only this firmware and our own `wscanfd` change.
- **Throughput limits from the host driver:** one frame per USB transfer each way (no packing, unlike `wscanfd`),
  about 32 000 transfers/s for both channels at the bus limit with echoes; at most 10 frames in flight per channel,
  about 1.2 ms of bus time for classic 8-byte frames at 1 Mbit/s, enough to keep the bus busy. Short FD frames at
  high data rates get closer to that limit: measure.

### USB.15 with `gs_usb`: raise the LPC546xx quirk flag

The device reports its features in the `bt_const` reply (`GS_USB_BREQ_BT_CONST`, field `feature`). Bit 9,
`GS_CAN_FEATURE_REQ_USB_QUIRK_LPC546XX` (in mainline since Linux 5.17, Dec 2021), makes the host add one byte to every
frame it sends (`classic_can_quirk`, `canfd_quirk`). **Without it every frame triggers USB.15:** the header is 12
bytes, so a classic frame is 20 bytes and an FD frame 76, both 4 more than a multiple of 8. With it they're 21 and
77.

So: **report bit 9, and keep the HAL's workaround on.** The flag keeps the workaround from ever triggering on frames
(no holds, no skips: full speed); the workaround still covers kernels older than 5.17, host software that ignores the
flag, and control transfers with such lengths (e.g. the 20-byte bit timing request). Check on the board that
`usb::usb15_stats` stays at zero holds during frame traffic. The firmware must accept both frame sizes (with and
without the extra byte).

### Plan for milestone 6 (5 Dec 2026, decisions taken)

From mainline `gs_usb.c` and two device-side implementations, all read 5 Dec 2026: candleLight_fw
(`~/Workspace/Repos/candleLight_fw`, 3e0a95d; STM32, including the FDCAN, an M_CAN) and CANnectivity
(`~/Workspace/Repos/cannectivity`, 06855d9; Zephyr). The user accepted the proposals below (5 Dec 2026).

**What the references do:**

| Topic | candleLight_fw | CANnectivity |
|---|---|---|
| Echo | as soon as the frame is in the controller's TX buffer, before any ACK | on the driver's TX-done callback (after the ACK), **also on failure** (only logged) |
| Dropped frames | never known | not reported ("no way to report a dropped frame") |
| Echo data | the frame as sent | zeros: the host keeps its own copy and reads only the header (and timestamp) |
| Timestamps | free-running 32-bit 1 MHz timer, read in software when the frame is handled | the same (counter or uptime); optionally latched at USB SOF for the `TIMESTAMP` request |
| State changes | error frame `CRTL` + `CNT`; TX or RX warning/passive by whichever counter is higher; `CRTL_ACTIVE` on return | `CRTL` + `CNT`, both TX and RX bits set; `RESTARTED` on the first error-active after bus-off |
| Bus errors | `PROT` + `BUSERROR` + `CNT`, LEC and DLEC both mapped into one frame; held back while received frames are pending, so they land after the last good frame | not supported |
| Bus-off | report `BUSOFF`, **wait 100 ms**, abort pending TX, restart, report `RESTARTED` | the Zephyr driver's recovery |
| Loopback | `LOOP_BACK` = external loopback; `LOOP_BACK` + `LISTEN_ONLY` = internal loopback; `LISTEN_ONLY` = bus monitoring | as the driver offers |
| One-shot | reported for the FDCAN: auto-retransmission off for the controller | if the driver can |
| M_CAN limits (`BT_CONST`) | nominal TSEG1 1..256, TSEG2 1..128, SJW 128, BRP 1..512; data TSEG1 1..32, TSEG2 1..16, SJW 16, BRP 1..32 | from the driver |
| Frame lengths from the host | at least the frame's size; extra bytes ignored | the same |

- candleLight also has feature bits **beyond mainline**: filters (16), TDC configuration (17) and a **host-triggered
  bus-off recovery** (18, request 32, added July 2026 by the `gs_usb` maintainer). With that bit, the firmware waits
  for the host instead of restarting by itself. Mainline `gs_usb` knows none of these, and bits 14..16 mean
  something else in another fork (Elmue's): we report no feature bit above 13 and implement none of these requests.
- The driver also turns timestamps on whenever the device reports them (so every IN transfer is 24 or 80 bytes),
  keeps `IDENTIFY` only with `sw_version` > 1, and treats a device with the strings "LinkLayer Labs" / "CANtact Pro"
  and `sw_version` <= 2 as a CANtact Pro (other request numbers): our strings must differ.
- Neither reference reports the LPC546xx quirk bit (STM32 has no USB.15).

**The protocol as the driver uses it.** Little endian throughout.
- **USB:** one interface (number 0, vendor class), and the driver takes its first bulk IN and first bulk OUT
  endpoint (up to Linux 6.12: always 0x81 and 0x02). **Both channels share them**: every frame carries its channel
  number.
- **Control requests** (vendor, to the interface; `wValue` = channel where it applies):
  - at probe: `HOST_FORMAT` (byte order word, accept it), `DEVICE_CONFIG` (channel count - 1, sw and hw version),
    then per channel `BT_CONST` (feature bits, CAN clock, timing limits) and `BT_CONST_EXT` (data phase limits);
  - at `ip link set up`: `BITTIMING`, `DATA_BITTIMING` (FD only), then `MODE` = start with flags (listen-only,
    loopback, one-shot, hardware timestamps, FD, bus-error reporting);
  - at `ip link set down`: `MODE` = reset;
  - anytime: `GET_STATE` (state, REC, TEC: `ip -details -statistics`), `TIMESTAMP` (the device's 32-bit
    microsecond clock, read every 30 min to track wraps).
  - Bit timing comes as `prop_seg`, `phase_seg1`, `phase_seg2`, `sjw`, `brp` in quanta of the clock we report in
    `BT_CONST`. The kernel computes them for any bit rate, within the limits we report.
- **Frames:** a 12-byte header (`echo_id`, `can_id` with Linux's EFF/RTR/ERR flags, DLC, channel, flags: overflow,
  FD, BRS, ESI, reserved), then 8 or 64 data bytes, then the 32-bit microsecond timestamp if hardware timestamps
  are on. From the host: 20 or 76 bytes, 21 or 77 with the LPC546xx quirk byte; `echo_id` 0..9 (at most **10
  frames in flight per channel**). To the host: `echo_id` = `0xFFFFFFFF` for a received frame, the frame's
  `echo_id` for its echo. **One frame per transfer each way:** the driver's IN buffers are 80 bytes, so no
  packing (unlike `wscanfd`). With timestamps on, every IN transfer has the full size (24 or 80 bytes): the driver
  reads the timestamp at a fixed offset, echoes included.
- **Error frames** are received frames with `CAN_ERR_FLAG` in `can_id`, classic, 8 data bytes as in
  `linux/can/error.h`. The driver reads the state from them (`CAN_ERR_CRTL` warning/passive, `CAN_ERR_BUSOFF`,
  `CAN_ERR_RESTARTED`). The overflow flag on any frame becomes an RX-overflow error frame in the driver.

**Features to report** (`BT_CONST.feature`): listen-only, hardware timestamps, FD, LPC546xx quirk (bit 9),
`BT_CONST_EXT`, bus-error reporting, `GET_STATE`. Clock: 60 MHz (as now). Limits, in time quanta, from Bosch's
M_CAN user manual (v3.3.1, same NBTP/DBTP layout as this chip's 3.2.1; checked 5 Dec 2026):

| | BRP | TSEG1 | TSEG2 | SJW |
|---|---|---|---|---|
| Nominal (NBTP) | 1..512 | **2**..256 | **2**..128 | 1..128 |
| Data (DBTP) | 1..32 (1..2 with TDC) | 1..32 | **2**..16 | 1..16 |

- TSEG1 = `prop_seg` + `phase_seg1`, as both references compute it. Each field holds the value minus one, and
  Bosch forbids 0 in NTSEG1, NTSEG2 and DTSEG2: hence the minimums of 2.
- candleLight reports 1 for all three of those minimums: off by one. The kernel picks such short segments only for
  bit times of very few quanta, but we report the correct values.
- NXP's UM10912 (Rev. 2.4) contradicts itself on the data phase: its DBTP table gives DTSEG1 and DTSEG2 as 0..15,
  while the same section says the field is 5 bits wide and the bit time reaches 49 quanta (that needs DTSEG1 up
  to 31). It also allows 0 in every field. Follow Bosch.
- The `mcan` crate (0.7.0) agrees with Bosch except the data TSEG2, which it allows from 1. The HAL's new
  constructor that takes the prescaler and segments must check against the table above.
- The DBRP limit with TDC fits the HAL's rule (TDC on only for a data prescaler of 1 or 2).
- **One-shot** (no retransmission): reported (decided 5 Dec 2026). The M_CAN can do it only per controller
  (CCCR.DAR), which is exactly what `gs_usb`'s per-channel mode asks for, and what candleLight does. Needs a HAL
  option.
- **Loopback:** reported (decided 5 Dec 2026), as candleLight: `loopback on` = external loopback (frames also go
  out on the bus), with `listen-only on` too = internal loopback (nothing on the bus).
- `IDENTIFY` (bit 5): reported since milestone 7 (5 Dec 2026): request 7, `wValue` = channel, 4 bytes, 1 = on,
  0 = off (`ethtool -p canN`); the channel's LED blinks blue and red, 100 ms each, as candleLight.
- Not reported: triple sampling (the M_CAN has none),
  termination (manual switches on this board), user ID, packet padding.

**What carries over from `can_chan`, and what changes there** (shared with `wscanfd`, which must keep working):
- carries over: one task per channel, rebuilt on configure; TX queue with USB backpressure; echo on the TX event;
  the ACK timeout; at most 4 frames in the M_CAN.
- a frame to send carries an opaque tag (the `echo_id`, or `wscanfd`'s echo flag) that comes back with its echo;
- timestamps in microseconds (`wscanfd` divides by 100);
- new events for the host interface: state changes with TEC/REC, protocol errors (when asked for), lost received
  frames, frames dropped with the reason;
- the control path must not wait: `embassy-usb`'s control request handler is synchronous. Requests go to the channel
  task through a queue, and `GET_STATE` reads a snapshot the channel task keeps up to date.
- one task for the shared IN endpoint (both channels' events, one frame per transfer), one for the OUT endpoint.

**HAL work first:**
- a bit timing given as prescaler and segments (the open question below; now required, since the kernel picks
  timings for any bit rate);
- one-shot (CCCR.DAR);
- the data phase limits and TDC as the M_CAN allows them.

**Goal 2 through `gs_usb`** (decisions below: user, 5 Dec 2026):
- ACKed: the echo, on the TX event (as now).
- **Dropped frames** (ACK timeout): an error frame `CAN_ERR_TX_TIMEOUT | CAN_ERR_ACK` (plus
  `CAN_ERR_CNT` with TEC/REC), then the frame's echo, so its slot is freed. The driver counts the frame as sent
  (`tx_packets`) and the sending socket sees it as sent: documented as a limit of `gs_usb`. Frames dropped by
  `MODE` = reset need nothing: the driver frees its slots itself.
  Neither reference reports dropped frames at all: this is ahead of both.
- **Bus-off policy.** The driver can't restart a channel, so the firmware must. As candleLight: report `CAN_ERR_BUSOFF`, wait 100 ms (a broken bus isn't hammered), drop the frames in flight (each
  reported as above), recover (the M_CAN then waits 129 x 11 recessive bits by itself), report `CAN_ERR_RESTARTED`.
  **What the host sees** (decided 5 Dec 2026, user): one error frame `CAN_ERR_BUSOFF` (+ `CNT`); then for each frame
  in flight an error frame `CAN_ERR_TX_TIMEOUT` (+ `CNT`, **without** `BUSOFF`) and its echo; then, 100 ms later,
  `CAN_ERR_RESTARTED`. `gs_update_state` counts every error frame with `BUSOFF` as a new bus-off, so the flag on each
  drop would inflate `ip -details -statistics`; an error frame can't name its frame anyway (no `echo_id`), so the
  host connects drops to the bus-off by order. `can_chan` cancels the frames at once on bus-off (only the recovery
  waits), so the drops come right after the `BUSOFF` frame, not 100 ms later as in candleLight.
  This is the only recovery there will be: `ip link … restart` and `restart-ms` stay unavailable, and the host can't
  change the delay. Document it. The delay lives in `can_chan`, so `wscanfd` gets it too (today it recovers at
  once).
- State changes: error frames with `CAN_ERR_CRTL` and `CAN_ERR_CNT` (TEC, REC); TX or RX warning/passive by
  whichever counter crossed the threshold (as candleLight), `CAN_ERR_CRTL_ACTIVE` on the way back.
- Protocol errors, with bus-error reporting on: `CAN_ERR_PROT | CAN_ERR_BUSERROR` with type and location, `CAN_ERR_ACK`,
  `CAN_ERR_PROT_TX` when sending. The HAL reports each kind once per read, which also limits error-frame storms.
  Nominal vs data phase: no field for it (known gap, see the table above); both go into one frame, as candleLight.
  Send them after the received frames already waiting, so the order matches the bus.
- Lost received frames: the overflow flag on the next frame (M_CAN FIFO overrun or our event queue full).
- **Timestamp source:** the 1 MHz time-driver clock (`embassy-time` ticks are microseconds
  already), read when the frame is taken from the FIFO: simple, jitter of the task latency (tens of us). Both
  references do the same. Later, if needed: M_CAN hardware timestamps (HAL work), and latching the clock at USB SOF
  for the `TIMESTAMP` request (as CANnectivity can).
- Echoes carry no data the driver reads: send the header and the timestamp at the full length, data bytes zeroed
  (no copy needed). Changed 5 Dec 2026 for goal 4: echoes carry the frame as the host sent it, kept in `gs_usb`'s
  `EchoStore` (not in the channel's events, which would cost ~8 %).

**USB device details:** VID:PID 1d50:606f. Strings (decided 5 Dec 2026): our own manufacturer and product strings
(not Waveshare's, candleLight's or "LinkLayer Labs" / "CANtact Pro"), and the EEPROM serial number as the serial
string, so udev can tell two adapters apart. Manufacturer "usb-can-fd-rs" (user, 5 Dec 2026: no "Waveshare" in
our names), product "usb-can-fd-rs gs_usb". Channel 0 is the case's CAN1, channel 1 CAN2 (as in `wscanfd`).

**Testing:** SocketCAN tools (`candump`, `cansend`, `cangen`) by hand first, then a test script in this repo
(Python, raw CAN sockets, needs root for `ip link`, like `crosswire_test.py`): frames both ways, classic and FD,
echoes, `noack` (error frame, then the echo), bus-off and recovery, protocol errors (e.g. different bit rates on
the two ports), timestamps (monotonic, close to the host clock). Then part B of the benchmark through `gs_usb`.

**Steps:**
1. HAL: bit timing from prescaler and segments; one-shot. **Done 5 Dec 2026:** `BitTiming { prescaler, … }`,
   limits `can::{NOMINAL_LIMITS, DATA_LIMITS, DATA_PRESCALER_MAX_TDC}` (report these in `BT_CONST`),
   `Config.automatic_retransmission`; tested on the board (HAL `can_async` steps 5-7). `can_chan` now passes
   InitCAN's prescaler through, so every timing within the limits works, not only bit rates that divide 60 MHz;
   `can_selftest.py` 37/37 afterwards. Left for step 2: a one-shot frame that fails leaves the M_CAN with no TX
   event (TXBCF set): `can_chan` must notice it (HAL: expose cancellations) instead of waiting for the ACK timeout.
2. `can_chan`: tags, microsecond timestamps, the new events, the non-waiting control path; `wscanfd` tests still
   pass. **Done 5 Dec 2026.**
   - HAL: `CanTxEvents::read_outcome` gives `TxOutcome::Sent(TxEvent)` or `TxOutcome::Unsent { marker }` (a marked
     frame cancelled or failed in one-shot mode); `CanTx::cancel_all`. Tested in HAL `can_async` steps 7-9.
   - `can_chan`: `TxRequest.tag`, `Event::{Rx, Echo, Dropped, State, BusError}` with `Instant` timestamps,
     `Config.{loopback, one_shot, bus_errors}`, `Chan::post` (doesn't wait), `bus_status()`, `take_lost()`.
     Details in "State", "Code".
   - Tests: `can_selftest.py` 37/37. Not covered by any `wscanfd` test (no one-shot, `noack` cancels every frame
     at once): an empty slot in the middle of the in-flight list (one-shot failures, bus-off cancellations), the
     bus-off delay, the `State` and `BusError` events. Cover them in step 6.
   - Throughput: burst at the baseline; window 4..16 about 7-8 % below it (accepted by the user; see
     "Performance").
3. `src/gs_usb/proto.rs`: requests, frames, error frames; host tests. **Done 5 Dec 2026** (17 host tests, checked
   against mainline `gs_usb.c` as of 5 Dec 2026). Found while writing it:
   - an echo must carry the FD flag of its frame: the driver reads the timestamp at offset 20 or 76 by that flag;
   - in CAN FD mode the host sends every frame at the FD size (76/77 bytes), classic ones included;
   - `HOST_FORMAT` and `DEVICE_CONFIG` come with `wValue` = 1; replies must have the exact size
     (`usb_control_msg_recv` refuses short ones); `GET_STATE` puts REC before TEC;
   - the driver counts every `CAN_ERR_BUSOFF` as a new bus-off, so a frame dropped because of bus-off gets
     `TX_TIMEOUT` (+ `CNT`) only; an ACK timeout gets `TX_TIMEOUT | ACK`; a failed one-shot frame `TX_TIMEOUT`;
   - state changes name the counter that reached the state (TX, RX or both), as Linux's `can_change_state`;
     protocol errors: ACK, bit 0 and bit 1 set `PROT_TX`; location CRC sequence, else ACK slot.
4. `src/gs_usb/mod.rs`: the USB device, control requests, IN and OUT tasks; `gs_usb` binds, `cansend`/`candump`
   work. **Done 5 Dec 2026:** `gs_usb` binds and creates `can0`/`can1` with the limits above; a smoke test (classic
   1M and FD 1M/5M BRS, one frame each way, bus-error reporting on) delivered every frame with its echo, no errors.
   The host turns hardware timestamps on (mode flags 0x1010 classic, 0x1110 FD).
5. Error frames, bus-error reporting, the bus-off policy, dropped-frame reports. **Done 5 Dec 2026:** the IN task
   turns `Dropped` into an error frame then the echo, `State` into `CRTL`/`BUSOFF` (with `RESTARTED` first when
   leaving bus-off), `BusError` into one `PROT` frame; the overflow flag goes on the next received or error frame.
   `scripts/gs_usb_test.py`: 31/31 (see "State"). Found while testing:
   - errors behind a transmit outcome (a failed one-shot attempt, retransmissions) reached the host after the
     outcome: the select takes the outcome first. Now `can_chan` reports recorded errors first (HAL `has_errors()`,
     one atomic load). Received frames still go before waiting errors (no timestamps on errors to order them by);
   - frames cancelled together (ACK timeout) are echoed in the controller's buffer order, not the order sent;
   - Linux refuses to send on a listen-only interface (EACCES), so internal loopback (`loopback` + `listen-only`)
     can't be used through `gs_usb`; still reported, since external loopback works;
   - with bus-error reporting on and nobody ACKing, one error frame per retransmission (~7100/s at 1 Mbit/s), as
     candleLight. Only when the user asks for `berr-reporting`; they're dropped first when the event queue is short
     of room. Left as is (user can ask for a limit).
6. The test script; the benchmark through `gs_usb`; compare with `wscanfd`. **Done 5 Dec 2026:**
   `scripts/gs_usb_test.py` (tests `roundtrip timestamps noack oneshot loopback listenonly buserror burst`, and
   `bench`; needs root); results in "Performance", "Through `gs_usb`".
7. `gs-usb` becomes the default feature. **Done 5 Dec 2026** (user), ahead of steps 5 and 6.

## Rules for this repo

- **This repo may become public. Write code, comments, docs and commit messages as if it were.**
- Describe the protocol only as far as this firmware needs it. Don't document or discuss other parts of Waveshare's
  firmware or software (commands this firmware doesn't implement, how their software works inside, their design
  choices). The private documentation folder (below) is where those notes stay.
- In the `wscanfd` interface, implement only the commands `wscanfd` uses (see "Milestones"). The protocol notes list
  more: those are out of scope.
- **Never write the EEPROM.** It holds the adapter's serial number, and there's no way to restore it from this
  repo. Read it only as "Reading the serial number from the EEPROM" describes. No command, debug path or test may
  write it.

## Decisions

| Topic | Decision |
|---|---|
| Location (user, 4 Dec 2026) | Own repo next to the HAL. The HAL comes from crates.io (0.1.0, user, 5 Dec 2026; was a path dependency): a HAL change reaches this firmware only once published, or through a temporary `[patch.crates-io]` to `../lpc54616-hal` while testing it. |
| Licence (user, 4 Dec 2026) | MIT OR Apache-2.0, as the HAL and PAC. |
| Goals (user, 4 Dec 2026) | Throughput first, error reporting second, Linux host compatibility third. |
| Windows (user, 5 Dec 2026) | Fourth goal: `gs_usb` host software on Windows/macOS (python-can, candle_api). |
| Host interfaces (user, 4 Dec 2026) | `gs_usb` is the target, `wscanfd` the milestone on the way; one per build, by crate feature. |
| `gs-usb` USB ID (user, 4 Dec 2026) | 1d50:606f (candleLight's). |
| Other software (user, 5 Dec 2026) | Plan without changes to anything but this firmware and our `wscanfd`: no upstream `gs_usb` patch (the former milestone 7 is dropped), no protocol extensions the mainline driver doesn't know. |
| Speed (user, 5 Dec 2026) | No hot code in SRAMX until the firmware is done (evaluated then); speed comes from the code. The 7-8 % window-test slowdown of milestone 6 step 2 is accepted for now. |
| Name (user, 5 Dec 2026) | No "Waveshare" in the names this project chooses (it may be a trademark, and this is an independent project): USB strings say "usb-can-fd-rs". The crate is `usb-can-fd-rs` (renamed 5 Dec 2026, user); the repo directory still has the old name. The crate docs (`src/main.rs`) say "not made or endorsed by Waveshare"; the Cargo.toml description just names the board. Naming the board it runs on, as a fact, stays. |
| Version (user, 5 Dec 2026) | One source: `version` in Cargo.toml, from 1.0.0 on. The `gs-usb` device reports it as USB bcdDevice as it is (1.2.3 = 0x0123, "1.23"; so major <= 99, minor and patch <= 9, checked at compile time); the DFU interface's name and the start log carry the version and `git describe` ("usb-can-fd-rs DFU 1.0.0 (075467a)"). Unchanged: `gs_usb`'s `DEVICE_CONFIG` sw_version (2: Linux reads features from it), `wscanfd`'s firmware version 0x0300 and bcdDevice 1.00. No DFU file suffix (`dfu-util` would compare it with the ROM's IDs, not ours). |
| `wscanfd` driver (user, 5 Dec 2026) | The user's fork (branch `Waveshare-USB-CAN-FD-B`), not upstream `harvie256/main`: only the fork has echo mode (a frame counts as sent on its echo, i.e. when ACKed). Upstream counts a frame as sent when USB takes it. |

## Where things are

- **`~/Workspace/Projects/lpc54616-hal`**: our HAL. It provides clocks, GPIO, a CTIMER time driver, CAN (`can::Can`,
  built on the `mcan` crate) and the USB1 high-speed device driver (`usb::Driver`, for embassy-usb). Read its
  `CLAUDE.md` first: board traps, driver internals, test results.
  - A bug in the HAL is fixed in the HAL; a register problem in the PAC (`~/Workspace/Projects/lpc54616-pac`).
    Never work around either one here.
- **`~/Workspace/Projects/waveshare-usb-can-fd-linux`** (branch `Waveshare-USB-CAN-FD-B`): the host side.
  - `kernel/wscanfd.c`: the SocketCAN driver. Its header comment lists what it works around today; several of those
    workarounds become unnecessary with this firmware (see "Design").
  - `wscanfd/`: the Python library (`protocol.py`, `device.py`), used by the tests.
  - `tools/crosswire_test.py`, a `.venv` with pyusb.
  - The `wscanfd` module is loaded on this machine, so it claims 04d8:0053 as soon as the device enumerates.
- **`/home/bogdan/Workspace/Doc/Wavweshare USB-CAN-FD-B/project/`**: private documentation folder, not for
  publication.
  - `protocol-and-firmware.md`: the protocol (frame layouts, records, replies).
  - `usb-descriptors.txt`, `hardware.md` (board, pins, LEDs), `traces/` (USB captures).
  - `rust-embassy.md`: the Rust project's planning notes; "What carries over unchanged" says where the host test
    scripts are. Add new findings there too.
  - `firmware-backup/README.md`: where the original firmware images and the restore script are.

## State (5 Dec 2026)

**Milestone 1 is done (4 Dec 2026).** `wscanfd` binds and logs the serial number, hw 2.00 and fw 3.00.

**Milestone 4 is done (5 Dec 2026):** the stock baseline is in "Performance".

**Milestone 5 is done (5 Dec 2026, user's call):** a USB race fixed in the HAL, flash prefetch on (HAL),
`opt-level = 3`. At or above stock everywhere in the benchmark except windows 1 and 2 of the window test, where
echoing on the ACK costs the frame's bus time in every round trip (see "Performance"). Size: 65 KB of flash. Left for
later: a larger echo window in `wscanfd` for this firmware (8 instead of 4: we pull ahead of stock from window 4 on),
and splitting the channel task (~20 us of CPU per frame).

**Milestone 6, the `gs-usb` interface, is done (5 Dec 2026, user's call).** `scripts/gs_usb_test.py` passes 31/31; the benchmark through `gs_usb` matches `wscanfd` at
milestone 5 in every burst case, at the bus limit (see "Performance", "Through `gs_usb`").

**HAL changes since milestone 5:** the USB 48 MHz clock is chosen by the HAL from any crystal
(`usb::Config.clock_source`, default `Auto`); `src/main.rs` asserts at compile time that it comes from the USB PLL.

**Milestone 2 is written and tested with the Python library and the kernel driver (4 Dec 2026).**
`can_selftest.py`: all 37 pass (5 Dec 2026, after GetPara (0x800E) was added for its `para` test; user's decision).
`crosswire_test.py` (kernel driver): 17/18 pass. The one failure is `noack`, as intended (it waits for an echo of
an unACKed frame); `wscanfd` counts those frames as `tx_errors` after its 3 s echo timeout instead of as sent.

Code:
- `src/main.rs`: 180 MHz (`CORE_HZ`; 160 MHz with `gs-usb-cangaroo-compat`), the LED task, the serial number, one
  task per CAN channel, then the host interface.
- `src/leds.rs`: the four LEDs (milestone 7; what each shows is in the module docs and in "The HAL calls…",
  LEDs). A task every 25 ms reads each channel's `bus_status()` and two flags the channel task sets
  (`Chan::mark_activity`, `Chan::mark_trouble`: one store per frame); SYS follows the USB device state (a
  `Handler` in both builds); `leds::detach()` before the DFU hand-over; `leds::identify()` for `gs_usb`'s
  `IDENTIFY`.
- `src/version.rs` and `build.rs`: the version (Cargo.toml), `git describe --always --dirty` of the build, and
  the bcdDevice made from them (see "Decisions", Version).
- `src/serial_number.rs`: reads it with the HAL's read-only `eeprom` driver (page 2, each word's bytes reversed).
- `src/can_chan.rs` (shared by both host interfaces): one task per channel. It owns its `Can` and builds it on
  start, drops it to stop or reconfigure. It talks to the interface through `CHANNELS[i]`:
  - `control()` (init, start, reset, clear, close, status; waits for the result) and `post()` (the same without
    waiting, for `embassy-usb`'s synchronous control handler); `bus_status()` (state, TEC, REC: a snapshot the task
    keeps current) and `take_lost()` (received frames lost since the last call);
  - `tx`: `TxRequest { frame, tag }`, 16 deep. The interface waits when it's full, so USB backpressure comes for
    free. The tag is opaque (the `gs_usb` echo ID; `wscanfd` uses `Some(0)` for "echo"); no tag, no echo;
  - `events`, 64 deep: `Rx`, `Echo` and `Dropped` (with the tag and the reason: ACK timeout, bus-off, failed),
    `State` (bus state with TEC/REC) and `BusError` (protocol errors per phase, only with `bus_errors`). Every
    event has a `Timestamp` (32 bits in the interface's unit: microseconds for `gs-usb`, 100 us for `wscanfd`),
    taken when the frame is read from the FIFO or the outcome arrives. Echoes and drop reports carry `Sent`, not the
    frame: the whole frame for `wscanfd` (its echo records hold it), only the FD flag for `gs-usb`. Received frames and bus errors leave the last 16 places free (`EVENT_RESERVE`): when that's all
    there is, they're dropped and counted as lost. Echoes and drop reports may use the reserve and wait when even
    that is full, since the host waits for them.
  - At most 4 frames are in flight (`InFlightList`, a `heapless::Deque` of slots: a resolved frame leaves an empty
    slot until it reaches the front, so nothing moves). Each frame is written with a marker; `read_outcome` gives
    its transmit event (sent and ACKed: the echo) or tells it was never sent (cancelled, or failed one-shot: a
    `Dropped` event).
  - ACK timeout (1 s since the frames in flight last made progress): `cancel_all`, each frame reported as dropped;
    the controller isn't restarted. Bus-off: report it, cancel the frames in flight, recover after 100 ms
    (`BUS_OFF_DELAY`), for `wscanfd` too.
  - `Config`: `loopback` (with `listen_only`: internal loopback, otherwise external) and `one_shot` (automatic
    retransmission off) map to the HAL's configuration.
- `src/wscanfd/proto.rs`: framing, checksum, payload parsers (InitCAN, StartCAN, Transmit, ResetCAN, ClearBuffer,
  GetStatus, GetPara, filter), the records, the replies. No hardware access; 15 host tests (see "Workflow").
- `src/gs_usb/proto.rs`: the `gs_usb` control requests and their replies, frames both ways, error frames (state
  changes, bus errors, restart, dropped frames). No hardware access; 17 host tests that read and write frames as the
  driver does.
- `src/gs_usb/mod.rs`: the USB device (1d50:606f, interface 0, bulk 0x81 IN and 0x02 OUT shared by both channels;
  MS OS 2.0 descriptors for WinUSB);
  the control handler (synchronous: checks timings against the HAL limits and keeps them per channel, `MODE` goes to
  the channel task with `post`, `GET_STATE` from `bus_status()`); the OUT task (one frame per transfer into the
  channel's `tx` queue, tag = `echo_id`; a frame that can't be built is reported `Dropped`, so the host gets its slot
  back); one IN task for both channels' events (taken in turn), one frame per transfer, an event becoming up to two
  frames. Timestamps per channel as `MODE` asked.
- `src/wscanfd/mod.rs`: the USB device; the command task (reads 0x01, handles each packet; Transmit goes to the
  channel's `tx` queue, the rest to `control()`, replies on 0x81); one records task per channel (0x82/0x83: packs as
  many whole records as fit in 511 bytes per transfer; the endpoint is armed only when there are records). Records
  are written straight from the events (no copy); events the protocol has no record for (dropped frames, state
  changes, bus errors) are skipped. Timestamps: microseconds / 100.
- Choices made while writing it (4 Dec 2026, to review): firmware version 0x0300; non-ISO CAN FD follows InitCAN's
  flag (`wscanfd` sets it from `fd-non-iso`, see "Design"); transmitter delay compensation on when the data
  prescaler is 1 or 2 (offset = data sample point); InitCAN modes other than 0/1 run as normal; GetStatus of a
  channel that isn't configured is all zeros except the channel byte.

Measured (`can_selftest.py`, ports wired together, 4 Dec 2026):
- `burst`, unpaced, both directions at once on the shared bus: classic 8 bytes at 1M, 2 x 1000 frames, 7319
  frames/s in all, none lost, in order; FD 64 bytes at 1M/5M BRS, 2 x 500, 6207 frames/s.
- `window`, classic 8 bytes at 1M, frames/s by echo window: 1: 2816, 2: 4846, **4: 6435** (stock: 6550), 8: 6758,
  16: 6755. Echo latency median 0.34 ms at window 1.
- `noack`: error warning, error passive, then the restart after 1 s; GetStatus afterwards shows PSR 0x070F.
- USB.15: 38 holds during the run, 0 skips, 0 too late.

Measured (`crosswire_test.py`, kernel driver, 4 Dec 2026), frames/s with the kernel's echo window of 4:
- one direction: classic 8 bytes at 1M 6286 / 6315; FD 64 bytes BRS 1M/5M 5641 / 5639;
- both directions at once (one shared bus): classic 2 x 3323, FD 2 x 2893;
- legacy mode (`tx_echo=0`, no echoes): classic 1584, FD both ways 2 x 779 (paced by the driver's model of the
  stock firmware, not by this firmware);
- USB.15: 58 holds, 0 skips, 0 too late.

Size (4 Dec, `opt-level = "s"`): 50 KB of flash, 40 KB of RAM.

## Milestones

1. **`wscanfd` binds to the device.** Framing and checksum, handshake (0x8001), device info (0x8005, with the serial
   number from the EEPROM), close (0x800A). The kernel then logs the serial number and the versions.
2. **CAN with today's protocol.** InitCAN (0x8002), StartCAN (0x8003), Transmit (0x8004), ResetCAN (0x8009) and the
   filter command (0x800B, accept-all first), as the kernel driver uses them; ClearBuffer (0x800C), GetStatus
   (0x800D) and GetPara (0x800E), which the Python library uses. Received frames and echoes on 0x82/0x83.
3. **The host tests pass**, with the two CAN ports wired together and the `wscanfd` build flashed
   (`--no-default-features --features wscanfd`). Run them with
   `~/Workspace/Projects/waveshare-usb-can-fd-linux/.venv/bin/python`:
   - `can_selftest.py`: 37 tests (location in `rust-embassy.md`, "What carries over unchanged").
   - wscanfd repo `tools/crosswire_test.py`: 18 tests. `noack` expects an echo for a frame nobody ACKed; with this
     firmware it fails, as intended (see "Echo"), until the test changes.
4. **Stock baseline.** Flash the original firmware back (restore script, see "Recovery"), run the benchmark
   (see "Performance"), then flash this firmware again. Can happen any time before milestone 5, the earlier the
   better.
5. **Throughput** above stock (goal 1), with `wscanfd`. Done 5 Dec 2026 (see "State").
6. **`gs-usb` interface (the target):** both channels, CAN FD, echo, error frames, bus-error reporting, state,
   timestamps (goal 2), and at least the throughput reached with `wscanfd`. `gs-usb` is already the default
   feature (5 Dec 2026). Done 5 Dec 2026.
7. **The LEDs.** Done 5 Dec 2026 (`src/leds.rs`; user's call). Checked on the board: the lamp test (all four blue,
   then red); `ethtool -p can0 5` (identify); CAN1 blue on `ip link … up`; an unACKed frame: red flashes (ACK errors
   while error active), then steady red (error passive, TEC 128: it stays until frames are ACKed); traffic flicker
   on both channels, and CAN1 back from red to blue once ACKed frames brought TEC below 96 (`cangen can0 -n 40` with
   `can1` up); `scripts/dfu-update.sh`: PWR and SYS stay red while the ROM's DFU mode writes (the ROM leaves these
   pins alone), then PWR red, SYS blue. Not checked (user: skip): the bus-off blink, SYS on USB suspend.
   `gs_usb_test.py bench` 39/39, unchanged: bursts 7105 / 7109, 5882 / 5884, both ways 3555 / 2943; window 1 / 2 /
   4 / 8 / 10: 3753 / 7382 / 7925 / 7963 / 7949 (before: 3714 / 7277 / 7842 / 7931 / 7934).

Later, if the repo goes public: a way to update the firmware without a J-Link, e.g. our own USB DFU mode.
- `README.md` (committed 5 Dec 2026) is a first version. **Before publishing, rework its "Installing" section**
  (user): step-by-step instructions for a stock adapter (first install; whether the ROM's USB ISP can replace the
  probe there, e.g. its MSC or DFU mode, is untested) and for an adapter already running one of our builds
  (`scripts/dfu-update.sh`, any build to any other).
- `gs_usb` has no update request; candleLight adds a DFU runtime interface whose detach jumps to the STM32 ROM
  bootloader, and `dfu-util` does the rest.
- **The LPC54616's boot ROM can do it** (UM10912 rev. 2.4, ch. 3 table 5 and ch. 5 table 80, read 5 Dec 2026): IAP
  command 57 (`ReinvokeISP`) with ISP type 9 = USB1 starts the ROM's USB ISP on our port, as mass storage by
  default or as **USB DFU** with byte 0 = `0xAA`. No bootloader of our own needed.
- Allowed on this board: our image's ECRP `0xFFFFFFFF` is "least restrictive" (ISP entry from IAP allowed), and
  the OTP ECRP word `0x8000_0001` leaves `CRP_ISP_DISABLE_IAP` (bit 7) clear.
- The ROM's USB1 MSC mode was seen on this board (1 Dec 2026): `1fc9:001c` "LPC MCU IFLASH", boot ROM 19.1, a drive
  `CRP DISABLD` with the flash as `firmware.bin` (replacing that file reprograms the flash; not tried).
- **The ROM's DFU mode, tried 5 Dec 2026** (a test build that called `ReinvokeISP` 8 s after start, with interrupts
  off, every NVIC line disabled and cleared, and a USB soft disconnect first; now `src/rom_isp.rs`): the adapter came back as **`1fc9:001e`** "LPC" (NXP Semiconductors, serial
  `ABCD123456789`, bcdDevice 19.01), high speed, one DFU-mode interface (class 0xFE/1/2) with two alternate
  settings, alt 0 "FLASH" and alt 1 "RAM". DFU 1.1, `wTransferSize` 512, upload and download supported,
  manifestation tolerant, will detach. `dfu-util` 0.11 (as root: no udev rule yet) lists it and **reads the whole
  flash** (`-a 0 -U`, 524288 bytes): identical to the flashed image (`rust-objcopy -O binary`) except two
  alignment gaps between sections, which read 0xFF (never programmed) where objcopy writes 0. A replug boots the
  firmware again.
- **Writing works too** (5 Dec 2026): `dfu-util -d 1fc9:001e -a 0 -D firmware.bin` with the default build as
  `rust-objcopy -O binary` (90 376 bytes, vector checksum and ECRP already in the image). Download 100 %, then
  `dfuMANIFEST`; the ROM then **starts the new firmware by itself** (`1d50:606f`, no replug), and `dfu-util` ends
  with "unable to read DFU status after completion (LIBUSB_ERROR_IO)", harmless: the device had already left. Read
  back over SWD, the flash equals the file byte for byte. `dfu-util` warns about the missing DFU suffix (`dfu-suffix
  -a` adds one). Not tried: what the "RAM" alt is for.
- **Written (5 Dec 2026), first for `gs-usb` builds:** `src/dfu.rs`, a DFU runtime interface (interface 1,
  "usb-can-fd-rs DFU", DFU 1.1; `DFU_DETACH` -> 50 ms -> `rom_isp::reinvoke_usb1_dfu`, which also holds both
  M_CANs in reset so the adapter leaves the bus); the device is composite now (bcdDevice 1.01), with the MS OS 2.0
  descriptors per function (interface 0 candleLight's GUID, interface 1 WinUSB with its own GUID);
  `udev/70-usb-can-fd-rs.rules` (1d50:606f and 1fc9:001e, `uaccess`); `scripts/dfu-update.sh [cargo options]`
  builds, makes `target/firmware.bin` and runs `dfu-util -d 1d50:606f,1fc9:001e -a 0 -D`. On the board:
  interface 1 enumerates, `gs_usb` still binds interface 0, and **the script updates the firmware without a probe**
  (5 Dec 2026, as the user, with the udev rule): `dfu-util` reads `appIDLE`, sends the detach, finds the ROM's
  DFU mode, writes 94 152 bytes, sees `dfuMANIFEST` then `dfuIDLE` and ends with "Done!" (no I/O error this
  time); the adapter comes back as 1d50:606f with `can0`/`can1`, and the flash read over SWD equals
  `target/firmware.bin`. A second update put a different build on (`--features gs-usb-cangaroo-compat`): the driver
  then reported the 80 MHz CAN clock, so the new image really runs. The udev rule needs a replug of a device that
  was already plugged in. `gs_usb_test.py` 31/31 on the default build with the DFU interface, bursts unchanged.
  Windows 10 (VM, `gs-usb-cangaroo-compat` build, 5 Dec 2026): two devices on WinUSB without a driver install
  (the CAN interface and "usb-can-fd-rs DFU"); cangaroo finds both channels, traces and stops cleanly. Not
  tested yet: python-can on Windows, `dfu-util` on Windows.
- **`wscanfd` builds have it too (written 5 Dec 2026, user's call):** safe, since the `wscanfd` driver binds
  interface 0 only (`USB_DEVICE_INTERFACE_NUMBER(…, 0)`, and its probe refuses other interfaces), and DFU is a
  separate interface, not a `wscanfd` command. `dfu::add(…, winusb)`: no MS OS descriptors there (the `wscanfd`
  device has none). The udev rule also covers 04d8:0053 (not our ID: it also matches stock adapters, harmlessly,
  they have no DFU interface). `scripts/dfu-update.sh` takes the USB ID the adapter has now (1d50:606f, 04d8:0053,
  or 1fc9:001e when already in the ROM's DFU mode), so any build replaces any other. Tested 5 Dec 2026, both ways:
  `gs-usb` -> `wscanfd` (the driver binds, can0/can1) and `wscanfd` -> `gs-usb`. Found on the way: the `wscanfd`
  device's control buffer was 64 bytes, and `embassy-usb` **panics** when a string descriptor doesn't fit: the
  DFU interface's name (~80 bytes) killed the firmware as soon as a host read it (fwupd did, 11 s after
  enumeration; every control request then failed with EPROTO). Now 128 bytes in both builds, with a compile-time
  check against `dfu::CONTROL_BUF_MIN`.

## The USB device (`wscanfd`)

`wscanfd` binds to VID:PID **04d8:0053**, interface 0, and checks for bulk endpoints 0x01, 0x81, 0x82 and 0x83.
Everything else is free to change. The scaffold keeps the original device's other details (`usb-descriptors.txt`):
bcdDevice 1.00, strings "NXP SEMICONDUCTORS" / "USB CANFD DEBUG", 500 mA, one vendor interface (class 0xFF), no
serial string descriptor. Since 5 Dec 2026 also interface 1, the DFU runtime interface (see "Milestones", "Later").

The adapter's serial number is stored in the chip's EEPROM, and the device info reply reports it. **The EEPROM is
read-only for this firmware: never write it, and never call anything that might** (see "Reading the serial number
from the EEPROM"). The same serial number could also go into a serial string descriptor, so udev can tell two
adapters apart; that only needs reading it before the USB device is built.

| Endpoint | Direction | Use |
|---|---|---|
| 0x01 | OUT | commands, and CAN frames to send on either channel |
| 0x81 | IN | command replies |
| 0x82 | IN | CAN1: received frames and echoes |
| 0x83 | IN | CAN2: received frames and echoes |

All bulk, 512 bytes. The original device also has a second OUT endpoint, 0x02, which `wscanfd` doesn't use: left out.

## Design (`wscanfd`)

What's known so far. Details of the protocol are in `protocol-and-firmware.md`.

- **InitCAN's bit timing** is given as prescaler and segment values for a **60 MHz CAN clock**. With the HAL: main
  clock 180 MHz, `can::Config.can_clock_hz = 60_000_000`.
- **Non-ISO CAN FD follows InitCAN's flag** (byte 30, `0x80`): `wscanfd` sets it when the interface is configured
  with `fd-non-iso on` (it offers both formats), the Python library with `non_iso=True`.
- **Handshake:** `wscanfd` sends a 32-byte challenge and doesn't check the reply, so any 32-byte reply works.
- **Device info:** report firmware version 0x0213 or higher: `wscanfd` turns on echo mode from 0x0213
  (`WS_FW_ECHO_MIN`).
- **Idle RX endpoints NAK.** While 0x82/0x83 have nothing to send, the IN isn't armed, so the host's request waits
  until there's data. The original firmware answered every poll at once with 8 zero bytes, which made `wscanfd` pace
  its polling with a timer (`idle_poll_us`, 1 ms by default): received frames after an idle period wait up to that
  long. With NAKs, a request is always pending and data goes out as soon as it exists. `wscanfd` should cope as it
  is (an idle answer just never comes); check it, then simplify the driver.
- **Replies:** 0x81 is armed only when a reply is ready.
- **Received frames:** an IN transfer carries whole records and at most 511 bytes, so it's never a multiple of 512
  and never needs a zero-length packet. Pack as many records into one transfer as are waiting: that's what keeps
  the USB side fast.
- **Echo** (requested per frame by its `transmit_type`): sent only when the M_CAN reports the frame as transmitted,
  i.e. another node ACKed it. `wscanfd` releases the frame's socket buffer on the echo, so the echo now means
  "ACKed". HAL: `CanTx::write_marked`, then `CanTxEvents::read` (the marker matches the event to the frame).
- **Frames nobody ACKs:** after 1 s without an ACK, restart the controller and drop the frames in flight (no echo).
  An embassy-time timer, not the hardware watchdog (WWDT). Telling the host about each dropped frame is goal 2:
  fully in `gs-usb`, in `wscanfd` only if it's cheap.
- **Frames in flight:** limit how many frames are in the M_CAN at once. The HAL sends in write order
  (`can::Config.tx_order` defaults to `TxOrder::Fifo`); the limit keeps down what the 1 s timeout has to drop, but
  too small a limit costs throughput: measure.
- **USB backpressure:** while the queue of frames to send is full, don't read 0x01. The host then gets NAKs and
  waits; nothing is dropped.
- **Single shot** (no automatic retransmission, also requested per frame): the M_CAN can only turn retransmission
  off for the whole controller (CCCR.DAR), not per frame. Ignored for now.
- **GetStatus** reports the M_CAN's real protocol status (PSR) and error counters.
- Not done yet: ID-range filters (only accept-all), the ESI bit on sent frames.

## Erratum USB.15

The chip has a USB bug: after an OUT transfer whose length is 4 more than a multiple of 8, the next IN transfer on
any endpoint can lose its first byte (it becomes 0). Some of this protocol's commands have such lengths, and every
reply and record starts with a fixed byte, so this would corrupt them.

**The HAL's USB driver works around it** (`usb::Config.usb15`, default `HoldAndSkip`). On the board it fixed all 288
affected transfers, including INs that were armed before the OUT arrived.

Still to check with real traffic: commands arriving while received frames are being sent (e.g. GetStatus polling
during CAN traffic). `usb::usb15_stats` counts the workaround's actions; its `skips_too_late` must stay 0. Since the
protocol may change (goal 3), padding commands to a safe length is another way out.

## Reading the serial number from the EEPROM

The serial number is in the EEPROM, which **must never be written**. To read it:

1. Turn on the EEPROM's clock (AHBCLKCTRL) and power (PDRUNCFG `PD_EEPROM`), then wait about 200 us.
2. Set `CLKDIV` to `ceil(core clock / 1.5 MHz) - 1`, and `RWSTATE` to RPHASE1 = 15 - 1, RPHASE2 = 8 - 1.
3. Read 5 words from **`0x4010_8100`** (page 2). Each word has its bytes reversed ("CBSU" is "USBC"); replace
   unprintable bytes with 0.

**The HAL does steps 1 and 2:** `lpc54616_hal::eeprom::Eeprom::new(p.EEPROM)`, then `read(0x100, &mut [u8; 20])`
(bytes in memory order: reverse each 4-byte group here, then replace unprintable bytes). The driver has no write
API. Tested on the board (HAL example `eeprom_read`, 4 Dec 2026): the serial number reads as 20 printable characters.
The NXP SDK's `EEPROM_Init` issues a program command: don't port it.

## Performance

Bus limits on the shared bus (both ports wired together): about 8000 frames/s in all for classic 8-byte frames at
1 Mbit/s, about 6200 for FD 64-byte frames at 1/5 Mbit/s with BRS. The benchmark below (milestone 4, 5 Dec 2026)
has stock and this firmware side by side. Summary (5 Dec 2026): both reach the bus limit in unpaced bursts; through
the kernel driver this firmware is about 8 % ahead in one direction (classic and FD) and equal in both directions;
in the window test it's ahead from window 4 on, behind at windows 1 and 2 (stock's echo doesn't wait for the ACK,
see below).

**The benchmark** (fixed 5 Dec 2026, before measuring stock: keep it unchanged so every run is comparable). Two
CAN ports wired together, nothing else on the bus. Run each part **3 times** and record the median; a part that
loses frames or reports errors is a failure, not a number.

- **A. Device level, no kernel driver** (pyusb; the script detaches `wscanfd` itself):
  `cd ~/Workspace/Projects/zephyr-waveshare-usb-can-fd && ~/Workspace/Projects/waveshare-usb-can-fd-linux/.venv/bin/python scripts/can_selftest.py burst window`
  - `burst`: unpaced, both directions at once on the shared bus; classic 8 bytes at 1M (2 x 1000 frames) and FD
    64 bytes at 1M/5M BRS (2 x 500). Record frames/s in all and whether all arrived in order.
  - `window`: classic 8 bytes at 1M, CAN1 to CAN2, 2000 frames each with at most 1, 2, 4, 8, 16 waiting for their
    echo. Record frames/s and the median echo latency for each.
- **B. Through the kernel driver** (needs root; `wscanfd` loaded with its default parameters: `tx_echo=-1`, i.e. echo mode from fw 2.13; part A detaches the driver, so reattach it first, e.g. pyusb `attach_kernel_driver(0)`, or replug):
  `sudo python3 ~/Workspace/Projects/waveshare-usb-can-fd-linux/tools/crosswire_test.py burst`
  - unpaced bursts of 2000 frames from sockets, classic 8 bytes at 1M and FD 64 bytes at 1M/5M BRS: can0 to can1,
    can1 to can0, then both at once. Record frames/s per direction, frames delivered, echoes and the `tx_dropped`
    / `tx_errors` deltas.

| Case | Stock 2.13 | This firmware, first (5 Dec) | Milestone 5 (5 Dec: USB race fix, flash prefetch, `opt-level = 3`) | **Now** (5 Dec: milestone 6 step 2) |
|---|---|---|---|---|
| A burst classic, both ways (in all) | 8046, in order | 7341, in order | 8036, in order | 8052, in order |
| A burst FD, both ways (in all) | 6208, in order | 6207, in order | 6210, in order | 6210, in order |
| A window 1 / 2 / 4 / 8 / 16 | **4903 / 7161** / 7379 / 7392 / 7511 | 2818 / 4835 / 6433 / 6783 / 6779 | 2953 / 5258 / **7456 / 7917 / 7998** | 2986 / 5109 / 6868 / 7375 / 7339 |
| A window echo latency, median ms | 0.20 / 0.27 / 0.53 / 1.08 / 2.12 | 0.35 / 0.41 / 0.62 / 1.18 / 2.36 | 0.33 / 0.37 / 0.54 / 1.00 / 1.96 | 0.33 / 0.39 / 0.59 / 1.06 / 2.13 |
| B classic can0→can1 / can1→can0 | 6570 / 6556 | 6291 / 6284 | **7088 / 7098** | not measured |
| B FD can0→can1 / can1→can0 | 5424 / 5442 | 5659 / 5654 | **5881 / 5884** | not measured |
| B classic both ways (each) | 3550 | 3378 | 3553 | not measured |
| B FD both ways (each) | 2940 | 2888 | 2943 | not measured |

**Through `gs_usb`** (5 Dec 2026, milestone 6 step 6): `sudo python3 scripts/gs_usb_test.py bench`, the mainline
driver, sockets, 3 runs, medians, no frames lost, no error frames. The bursts are part B's cases (2000 frames,
extended IDs). The window test sends part A's frames (classic, ID 0x100, 8 bytes, at 1M, can0→can1) but through the
kernel and sockets, and the driver allows at most 10 frames in flight per channel.

| Case | `gs_usb` | `wscanfd` milestone 5 (part B) |
|---|---|---|
| Burst classic can0→can1 / can1→can0 | 7104 / 7108 | 7088 / 7098 |
| Burst FD can0→can1 / can1→can0 | 5882 / 5884 | 5881 / 5884 |
| Burst classic both ways (each) | 3556 | 3553 |
| Burst FD both ways (each) | 2943 | 2943 |

- Every burst is at the bus limit (an extended 8-byte frame takes about 140 us at 1 Mbit/s), with one frame per USB
  transfer and an echo per frame: the USB side isn't the limit.
- Window test (part A's frames; `sudo python3 scripts/gs_usb_test.py window`), against part A (pyusb, no kernel):

| Window | 1 | 2 | 4 | 8 | 10 (part A: 16) |
|---|---|---|---|---|---|
| `gs_usb`, frames/s | **3714** | **7277** | **7842** | **7931** | **7934** |
| `gs_usb`, echo latency median ms | 0.26 | 0.26 | 0.50 | 1.00 | 1.25 |
| `gs_usb`, echoes without the frame (68ec1cb) | 3650 | 7697 | 7879 | 8025 | 8030 |
| `gs_usb` before the ceiling work, frames/s | 3599 | 6655 | 7124 | 7193 | 7200 |
| `wscanfd` milestone 5, part A | 2953 | 5258 | 7456 | 7917 | 7998 |
| `wscanfd` now (step 2), part A | 2986 | 5109 | 6868 | 7375 | 7339 |
| stock 2.13, part A | 4903 | 7161 | 7379 | 7392 | 7511 |

  - Window 1 beats `wscanfd` by ~25 % even with the kernel in the loop; stock is still ahead there (its echo doesn't
    wait for the ACK, so its round trip doesn't include the frame's ~120 us on the bus): the price of goal 2.
  - From window 2 on, ahead of stock and of `wscanfd` at milestone 5; windows 8 and 10 at the bus limit (~8000).
  - Measured 5 Dec 2026 with echoes carrying the frame (`EchoStore`, goal 4); `gs_usb_test.py` 31/31 on that build.
    Part A has no kernel, so the columns aren't comparable one to one.
  - Before the ceiling work (first row below the medians) it levelled off at ~7200 frames/s: the firmware's CPU, see
    "The ~7200 ceiling" below. Measured again after it (5 Dec 2026): `gs_usb_test.py` 31/31, `bench` 39/39, bursts
    unchanged (7104 / 7108, 5882 / 5885, both ways 3555 / 2943: all at the bus limit for extended IDs).
- The first window run used extended IDs (~140 us per frame on the bus): ~6925 frames/s from window 4 on.

**The ~7200 ceiling** (5 Dec 2026). `scripts/gs_usb_test.py burststd`: unpaced bursts of 4000 classic 8-byte
standard-ID frames at 1M (bus limit ~8000 frames/s). The firmware is CPU-bound: no idle time during a burst, ~137 us
of CPU per frame at the start. Found with the `prof` feature (see "Workflow"):
- not the host: the xHCI re-polls a NAKing bulk IN every ~3 us (counted on the board), so there's no NAK back-off
  to avoid, and double-buffered endpoints wouldn't help;
- interrupts are small (~12 us per frame); the tasks take the rest. PC sampling during a burst: `memcpy` ~22 % (most
  of it in the misaligned and byte-wise paths), `embassy-sync` queue locks and critical sections ~15 %, the channel
  task's own code ~24 %, executor and select overhead ~10 %, the HAL's USB `write` ~9 %. No single hot spot;
- a frame (`Frame`, 76 bytes: always 64 data bytes) was copied ~14 times on its way through the queues, the
  in-flight list and the events;
- tried and dropped: taking ready work with `try_*` before building the channel task's `select4` (and the IN task's
  `select`): polls went from ~2.7 to ~1.2 per frame per channel, the CPU per frame didn't change.

| Change | One direction (frames/s) | Both (in all) |
|---|---|---|
| Before (with light profiling) | 7065 / 7062 | 7041 |
| Echoes carry `Sent` (FD flag) instead of the frame | 7362 / 7350 | 7316 |
| 32-bit `Timestamp` in events instead of `Instant` | 7417 / 7430 | 7356 |
| The same, without profiling | 8046 / 8016 | 7668 |
| Queued frames and events taken after the wait, not through the select's result | **8046 / 8111** | **8082** |

The first three rows had the profiling compiled in, which cost ~8 %. With both directions at once, PC sampling
(`burstboth`) still showed ~25 % in `memcpy`/`memclr`; the IN task's `select` over the two event queues moved each
80-byte event three times, the channel task's `select4` each frame to send likewise. Both now wait with
`poll_ready_to_receive` and then `try_receive` (only these tasks take from those queues): every standard-ID burst is
at the bus limit.

Echoes carrying the whole frame again (experiment, 5 Dec 2026, on top of the last row; reverted): standard-ID
bursts 7428 / 7445, both 7409 (-8 %); window 1 / 2 / 4 / 8 / 10: 3689 / 6982 / 7363 / 7405 / 7406 (window 1 the same,
2-10 -6 to -9 %); extended-ID bursts unchanged (bus-limited). So the frame in the event costs ~8 % wherever the CPU
is the limit: keep it out of `gs-usb`'s echoes.

Echoes carrying the frame from `gs_usb`'s `EchoStore` instead (goal 4, 5 Dec 2026, kept): standard-ID bursts
8046 / 8054, both 8043 (at the bus limit, -0.5 % at most); window 1 / 2 / 4 / 8 / 10: 3714 / 7277 / 7842 / 7931 /
7934 (window 2 -5 %, the rest within ~1 %); extended-ID bursts unchanged; `gs_usb_test.py` 31/31.

Candidates if more is needed (window 1 and 2 are latency, not CPU): the IN task (~22 us per USB transfer, two transfers per frame); the HAL's `arm_in` runs
the whole USB interrupt handler on every IN arm (USB.15 workaround), even with no OUT completed (HAL change: ask);
one lock per queued event instead of two (`Chan::push`); fewer copies of received frames (a HAL wait-until-readable
for the RX FIFO, so the envelope isn't moved through the `select4` result either: HAL change, ask).

**After step 2 of milestone 6** (5 Dec 2026): the window test is 7-8 % slower from window 4 on; accepted for now
(user), measure again at step 6 through `gs_usb`, which changes the hot path anyway. From window 4 on, the window test
is CPU-bound: every frame costs work on both channels and on USB. What was found with the cycle counter (DWT
CYCCNT, per branch of the channel task's loop, against the step 1 firmware on the same HAL):
- handling a TX outcome went from ~970 to ~3500 cycles: the first in-flight list built a new array per removal
  (`remove_range`) and the echo was queued with an awaited call, so a ~350-byte iterator and the event were kept
  across an `.await`. Fixed (a ring that takes the front slot, `try_send` with the wait only when the queue is
  full): ~770 cycles. This was the burst regression (7350 -> 8050).
- the `wscanfd` records task copied each event into a record struct: writing from `&Event` gained ~3 % in the
  window test.
- left: receiving a frame costs ~450 more cycles in the channel task (`Event` grew from 80 to 96 bytes with the
  `Instant`; `push` locks twice). And code layout: with the cycle counter code compiled in, the firmware ran faster
  (window 8 / 16: 7733 / 7719), so flash layout (wait states, prefetch) moves results by a few percent: time
  each change and run the benchmark 3 times.
- ruled out: the HAL's `read_outcome` (the plain TX event read was no faster) and the queue-empty (TFE) wake.

**Windows 1 and 2:** this firmware echoes on the ACK (goal 2), so every round trip includes the frame's time on the
bus (~120 us for a classic 8-byte frame at 1 Mbit/s). Small windows pay for that; from window 4 on it no longer
matters. The analysis of the stock numbers is in the private notes (`rust-embassy.md`).

**Where the time goes** (cycle-counter stamps along CAN1's echo path, window 1, 5 Dec 2026, now): host turnaround
~90 us; OUT to the frame queued for the channel task 12 us; to the channel task 15 us; write to the M_CAN 5 us; bus
and TX event 156 us (~120 us of it the frame); to the records task 24 us (CAN2's receive work runs in between); IN
transfer 37 us. One poll of the channel task's `select4` costs ~5.6 us (no single branch dominates: 0.5 to 2 us
each); splitting the task would save ~20 us of CPU per frame.

Why Embassy should do better: no threads and no context switches. A USB transfer completes in an interrupt, wakes a
task, and the data is copied once. Levers if it isn't enough:
- NAKing idle endpoints (see "Design"), so received data never waits for the host's next poll;
- more frames in flight; several records per IN transfer; several frames per OUT transfer (a protocol change);
- fewer copies and smaller events (e.g. `u32` microsecond timestamps), one lock per queued event, fewer polls
  (split the channel task: each `select4` poll costs 1000-2000 cycles, about twice per frame per channel);
- hot code in SRAMX (32 KB, no wait states; flash at 180 MHz has wait states). That needs our own `memory.x`
  instead of the HAL's `memory-x` feature; see `rust-embassy.md`. **Not before the firmware is done** (user,
  5 Dec 2026): until then, speed comes from the code;
- double-buffered USB endpoints, once embassy-usb-driver has the allocation hooks (HAL `CLAUDE.md`, "USB").

## Workflow

- **Build:** `cargo build --release` and `cargo clippy --release` must stay free of warnings, for both features
  (`wscanfd`: add `--no-default-features --features wscanfd`, also to `cargo run`), with and without `prof`, and
  `gs-usb-cangaroo-compat`.
- **Host tests** (protocol code only, no embedded dependencies):
  `rustc --edition 2024 --test src/wscanfd/proto.rs -o target/proto-test && target/proto-test` and
  `rustc --edition 2024 --test src/gs_usb/proto.rs -o target/gs-usb-proto-test && target/gs-usb-proto-test`.
- **Board tests through `gs_usb`** (ports wired together, `gs-usb` build flashed, needs root: the user runs it):
  `sudo python3 scripts/gs_usb_test.py [test ...]`.
- **Profiling:** feature `prof` (off by default; `src/prof.rs`, user's decision 5 Dec 2026): CPU time and polls per
  task, idle time and time per interrupt, logged once a second while the CAN channels are busy. With
  `PC_SAMPLING = true` in `src/prof.rs`, SysTick also samples PC, LR and R2 at ~8 kHz from the first CAN interrupt
  and logs 1365 samples once (`pcs …` lines); map them with `addr2line -e <elf> -f -i -C`. Profiling costs ~8 %
  of the CPU: compare numbers only between builds with the same features.
- **Run:** `cargo run --release` flashes the board with probe-rs and shows the defmt log over RTT. As in the HAL,
  run it in the background with the output going to a file, and read the file afterwards.
- **Flashing:** ask the user before the first flash of each session. The HAL's permission to flash covers only its
  own examples, and this repo has no `.claude/settings.local.json` yet.
- **There is only one board.** Nothing that could brick it, and don't try to reproduce hangs. Never touch the EEPROM
  or the ECRP word.
- **Recovery:**
  - Back to the original firmware: the restore script in the documentation folder's `firmware-backup/README.md`
    (J-Link).
  - If a firmware wedges the bus so probe-rs can't attach: the J-Link procedure in the HAL's `CLAUDE.md`, "State".
- **Host setup:** udev rules `70-wscanfd.rules` (04d8:0053) and `71-embassy-testusb.rules` (c0de:cafe, the HAL's
  loopback example). pyusb is in the wscanfd repo's `.venv`.
- **Commits:** only when the user asks. Short imperative messages, optionally prefixed with the area (`USB: …`,
  `Proto: …`).
- Keep this file current: state, milestones, findings.

## The HAL calls this firmware needs

- **Clocks:** `lpc54616_hal::init(config)` with
  `config.clocks = ClockConfig::pll(PllSource::ClkIn(ClkIn::Crystal(12_000_000)), 180_000_000)`.
- **USB:** `usb::Driver::new(p.USB1, p.USBHSH, Irqs, usb::Config::default())`, with
  `USB1 => usb::InterruptHandler<peripherals::USB1>` in `bind_interrupts!`. Example: the HAL's
  `examples/usb_loopback.rs`.
- **CAN:** `can::Can::new(p.CAN0, p.PIO1_2, p.PIO1_3, Irqs, &mut message_ram, config)`, which returns
  `Result<Can, ConfigError>`, with `CAN0_IRQ0 => can::InterruptHandler<peripherals::CAN0>` in `bind_interrupts!`.
  The `MessageRam` must not cross a 64 KB boundary. `split()` gives `tx`, `rx`, `tx_events` and `properties`.
  Exact signatures: the HAL's `src/can/driver.rs`.
  - **Changing the configuration (InitCAN, ResetCAN) means dropping the `Can` and building a new one** from
    `reborrow()`ed singletons. The task layout has to allow that, e.g. one task per channel that owns its `Can` and
    takes commands from an `embassy-sync` channel. The HAL's `examples/can_async.rs` drops and rebuilds a `Can`.
- **Errors (goal 2):** `properties` has `bus_state()` (`BusState::{ErrorActive, ErrorWarning, ErrorPassive,
  BusOff}`), `error_counters()` (TEC, REC, receive error passive), `take_errors()` / `wait_errors()` and `recover()`
  (bus-off recovery is manual). `Errors` holds the protocol errors per phase (`nominal_phase()`, `data_phase()`:
  stuff, form, ACK, bit 0, bit 1, CRC), `rx_overrun()`, `tx_event_lost()` and `state_changed()`.
- **Channels and pins:** the case's "CAN1" is M_CAN0 (TX PIO1_2, RX PIO1_3) and "CAN2" is M_CAN1 (TX PIO0_1, RX
  PIO0_0). The protocol's channels 0 and 1 follow the case's numbering.
- **LEDs** (user's probing, 5 Dec 2026; matches the stock firmware's LED driver in `hardware.md`): each is a red and
  a blue LED in anti-parallel between two GPIOs. A high and B low = red, A low and B high = blue, both low = off.

  | LED | Pin A (high = red) | Pin B (high = blue) |
  |---|---|---|
  | PWR | PIO1_12 (62, R16) | PIO1_26 (63) |
  | CAN1 | PIO1_24 (57, R14) | PIO0_7 (61) |
  | CAN2 | PIO0_8 (64, R17) | PIO1_29 (81) |
  | SYS (case label; "STA" in older notes) | PIO1_22 (43, R15) | PIO1_23 (46) |

  PIO1_5 and PIO1_6 are plain outputs the stock firmware drives low (not LEDs, use unknown): kept low. PIO0_8 is also
  SWO, so CAN2's LED rules out SWO trace.

  What they show (`src/leds.rs`, first proposal, 5 Dec 2026): lamp test at start (all blue, then all red, 250 ms
  each); PWR red; SYS off until the USB device is configured, then blue (off while suspended), red during the DFU
  hand-over; CAN1/CAN2 off while the channel isn't on the bus, blue when error active (off for 50 ms on traffic, at
  most ~10 times a second), a 100 ms red flash on a problem (frame dropped, protocol error, received frames lost),
  red for error warning/passive, red blinking at 4 Hz for bus-off, blue/red for identify.

## Timestamps

The M_CAN timestamps each received frame (and each TX event) with a 16-bit counter. The HAL currently runs that
counter in bit times, which wraps quickly and depends on the bit rate. Hosts want microseconds (`gs_usb` carries a
32-bit microsecond timestamp per frame). Options, to decide with the HAL: run the M_CAN counter from a microsecond
source (the M_CAN can use an external timestamp counter), or read the free-running 1 MHz time-driver timer when the
frame is taken from the FIFO (simple, but adds the interrupt latency as jitter). Either way it's HAL work first.

## Open questions

- **How much of goal 2 `wscanfd` gets** beyond echo-on-ACK and GetStatus, now that `gs-usb` is where it happens.
  Probably only what's cheap to add on both sides.
- **Module layout.** One module per host interface (`wscanfd/`, with `proto.rs` for the pure protocol code),
  `can_chan.rs` (one task per CAN channel, shared by both interfaces), `serial_number.rs`.
- **The command task sends replies itself** (it waits for the host to read each one before reading 0x01 again).
  That's fine for commands. Once Transmit frames share 0x01 (milestone 2), a reply the host doesn't read would
  stall TX too: decide then whether replies go through their own task.

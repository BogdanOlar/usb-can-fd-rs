# usb-can-fd-rs

Open-source firmware for the [**Waveshare USB-CAN-FD-B**](https://www.waveshare.com/wiki/USB-CAN-FD), a dual-channel isolated USB to CAN FD adapter. 

> [!WARNING]
> **Not official software.** This is an independent project, not made, endorsed or supported by Waveshare.
> "Waveshare" is a trademark of its owner, used here only to name the hardware this firmware runs on.
> Installing it replaces the adapter's original firmware; the flasher saves it first, so it can be put
> back (see [Installing](#installing)).

![WS USB-CAN-FD-B](doc/images/WS_USB-CAN-FD-B_out.jpg)

![WS USB-CAN-FD-B](doc/images/WS_USB-CAN-FD-B_in.jpg)

Built around the NXP LPC54616J512 controller (Cortex-M4F).

Written in Rust with [Embassy](https://embassy.dev), on [lpc54616-hal](https://github.com/BogdanOlar/lpc54616-hal). 

This firmware implements the Geschwister Schneider USB/CAN ([gs_usb](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/net/can/usb/gs_usb.c)) device protocol, used by the [candleLight](https://github.com/candle-usb/candleLight_fw) adapters:

- **Linux:** the mainline `gs_usb` driver binds to it by itself (USB ID `1d50:606f`). Every SocketCAN tool works
  (`ip link`, `candump`, `cansend`, `cangen`, …).
- **Windows:** WinUSB binds by itself (MS OS 2.0 descriptors, Windows 8.1 and later), so software that speaks
  `gs_usb` over WinUSB or libusb finds the adapter without a driver installation. Tested with CANgaroo (see
  [CANgaroo](#cangaroo)) and SavvyCAN (see [SavvyCAN](#savvycan)). python-can's `gs_usb` interface is supported but
  not tested on Windows yet.

## What it reports

The goal is that the host can trust what it sees on the bus:

- **Sent frames are echoed only once another node ACKed them.** "ACKed" means at least one node received the frame
  without errors, the strongest guarantee CAN gives.
- **Frames that couldn't be sent are reported** as an error frame just before the frame's echo, with the reason:
  - no ACK within 1 s: `CAN_ERR_TX_TIMEOUT | CAN_ERR_ACK`
  - bus-off: `CAN_ERR_TX_TIMEOUT`, after the bus-off's own `CAN_ERR_BUSOFF` error frame
  - a failed one-shot attempt: `CAN_ERR_TX_TIMEOUT`
- **Bus state changes** (error warning, error passive, bus-off, back to error active, restarted) as error frames,
  with the error counters (TEC, REC). The counters are also in `ip -details -statistics`.
- **Protocol errors** (bit 0, bit 1, stuff, form, CRC, ACK; in the nominal and the data phase alike) as error frames,
  when the interface has `berr-reporting on`.
- **Received frames the adapter had to drop** (its CAN controller's receive FIFO or its queue to the host was
  full): the overflow flag on the next frame to the host, which Linux turns into an RX-overflow error frame. It
  says that frames were lost, not how many.
- **Timestamps** in microseconds for received frames and echoes (Linux turns hardware timestamps on by itself).

It supports both channels (`CAN1`, `CAN2`), classic CAN and CAN FD (with bit rate switching; data phase tested up to 5 Mbit/s), and
these modes:

- **listen-only:** receives without ever transmitting, not even ACKs or error flags, so it doesn't disturb the bus
- **loopback:** the adapter also receives the frames it sends, while they still go out on the bus
- **one-shot:** each frame is tried once, with no retransmission when it loses arbitration, isn't ACKed or hits an
  error; a failed frame is reported as above.

## Limitations

From the `gs_usb` protocol and Linux's `gs_usb` driver, which this firmware uses as they are:

- **A frame that couldn't be sent still counts as sent** in Linux: the `gs_usb` protocol has no way to mark a
  transmission as failed (an echo only frees the frame's slot), and Linux's `gs_usb` driver counts every echo as a
  sent frame and gives it back to the sending socket as sent. The error frame just before the echo is the only
  report; read error frames (`candump -e any,0:0,#FFFFFFFF`) to see it.
- **No restart from the host:** the `gs_usb` protocol has no request to recover from bus-off, so Linux's `gs_usb`
  driver refuses `ip link set … type can restart` and `restart-ms`. The firmware recovers by itself instead. Its
  choices: it reports bus-off, drops the frames in flight (each reported as above), waits 100 ms so a broken bus
  isn't hammered, recovers and reports the restart. Frames still waiting to be sent go out after the restart.
- **No nominal or data phase in protocol errors:** the error-frame format (Linux's, which the `gs_usb` protocol
  carries) has no field for it, so errors from both phases go in one error frame.
- **Internal loopback** (`loopback on` with `listen-only on`) is offered, but Linux refuses to send on a listen-only
  interface; external loopback (`loopback on` alone) works.
- **No hardware filters:** the `gs_usb` protocol, as Linux's `gs_usb` driver knows it, has no request for them.
  Filter on the host (`candump` filters, `CAN_RAW_FILTER` on a socket).

In this firmware:

- **Timestamps** are taken when the firmware reads the frame from the CAN controller, so they jitter by tens of
  microseconds.

## Building

These instructions assume you are on Linux, but Windows should be pretty much the same.

You need Rust installed: [rustup](https://rustup.rs/) is usually the way to go.

Add the `thumbv7em-none-eabihf` target (for the NXP LPC54616J512 controller).

```sh
rustup target add thumbv7em-none-eabihf
rustup component add llvm-tools
```
Clone the repository

```sh
git clone https://github.com/BogdanOlar/usb-can-fd-rs.git
```
```sh
cd usb-can-fd-rs
```

Build the FW images:

```sh
tools/scripts/build-images.sh
```
Firmware images will be created in `target/images/`

Build the flasher tool:

```sh
cd tools/flasher && cargo build --release
cd ../..
```

The flasher tool executable will be in `tools/flasher/target/<host>/release/`

## Installing

The firmware can be installed as an over-USB update. No debug probe needed.

Either [build](#building) the FW images and the flasher tool (for your OS) contained in this repository, or get the files you need from the Github repository [releases](../../releases).

| Image                                                | Host OS        | Description                                                                                                 |
|------------------------------------------------------|----------------|-------------------------------------------------------------------------------------------------------------|
| `usb-can-fd-rs-<version>-gs-usb.bin`                 | Linux, Windows | **Recommended**: `gs_usb`-compatible firmware: can be used with Linux & Windows.                            |
| `usb-can-fd-rs-<version>-gs-usb-cangaroo-compat.bin` | Windows        | CANgaroo and SavvyCAN on Windows (see [CANgaroo](#cangaroo), [SavvyCAN](#savvycan)), not necessary on Linux |
| `usb-can-fd-rs-<version>-wscanfd.bin`                | Linux          | [`wscanfd`-compatible](https://github.com/harvie256/waveshare-usb-can-fd-linux)                             |

You should also get the flasher tool for your particular OS:

| OS      | Flasher tool file(s)                                               | Status     |
|---------|--------------------------------------------------------------------|------------|
| Linux   | `usb-can-fd-rs-flasher-<version>-x86_64-unknown-linux-musl.tar.gz` |            |
| Windows | `usb-can-fd-rs-flasher-<version>-x86_64-pc-windows-msvc.zip`       |            |
| Apple   | `usb-can-fd-rs-flasher-<version>-<arch>-apple-darwin.tar.gz`       | Untested   |

Each archive holds the program, `usb-can-fd-rs-flasher` (`usb-can-fd-rs-flasher.exe` on Windows). Unpack it next to
the firmware image: on Windows with Explorer's *Extract All*, on Linux and macOS with `tar xf`. On Linux and macOS
run it as `./usb-can-fd-rs-flasher`, with the same commands as the Windows examples below.

```powershell
PS C:\Users\Test\Downloads\usb-can-fd-files> dir
    Directory: C:\Users\Test\Downloads\usb-can-fd-files
Mode                 LastWriteTime         Length Name
-a----         12/6/2026   4:44 AM          98144 usb-can-fd-rs-1.0.1-gs-usb-cangaroo-compat.bin
-a----         12/6/2026   4:44 AM          98152 usb-can-fd-rs-1.0.1-gs-usb.bin
-a----         12/6/2026   4:44 AM          94264 usb-can-fd-rs-1.0.1-wscanfd.bin
-a----         12/6/2026   5:16 AM        1005056 usb-can-fd-rs-flasher.exe
```

### 1. Prerequisites
--------------------

#### Linux

Add the [`udev` rules](tools/udev/70-usb-can-fd-rs.rules) for the adapter:

```sh
sudo cp tools/udev/70-usb-can-fd-rs.rules /etc/udev/rules.d/ && sudo udevadm control --reload
```

#### Windows

The **original** firmware which comes with the adapter needs a driver before the flasher can see it.
Without one, Device Manager shows an "Unknown device" (code 28) and the flasher says "no adapter found". 

You can install Waveshare's software package, OR assign Windows' own WinUSB driver with [Zadig](https://zadig.akeo.ie): 

*Options → List All Devices*, pick the device with USB ID `04D8` `0053` (listed as "Unknown Device"), choose *WinUSB*, *Install Driver*.

![zadig winusb](doc/images/zadig_winusb.png)

After driver installation a new USB device should appear in Device Manager, and the flasher tool `status` command should report "found the stock firmware"

```powershell
.\usb-can-fd-rs-flasher.exe status
```
```text
info: found the stock firmware
```

### 2. **Install this firmware over the stock firmware**
--------------------------------------------------------

```powershell
.\usb-can-fd-rs-flasher.exe install usb-can-fd-rs-1.0.1-gs-usb.bin
```

Unplug the USB adapter when the flasher requires it, and you should have a working `gs_usb`-compatible firmware running on the adapter:

```text
info: found the stock firmware
info: sending it to the boot ROM's drive mode (takes about 5 s)
info: serial USBCANFDxxxxxxxxxxxx, firmware 2.13
info: waiting for the drive
info: found the drive at F:\
info: saved the adapter's firmware into firmware-backup-USBCANFDxxxxxxxxxxxx.bin: keep it, it puts that firmware back (`restore`)
info: writing 100 %
info: written and read back: the flash holds the image
action: unplug the adapter and plug it in again: it then starts its firmware
info: done: the adapter runs usb-can-fd-rs, gs-usb build, version 1.0.1, serial USBCANFDxxxxxxxxxxxx
```

The `install` command will also have created a new `.bin` file containing the original firmware which was on the adapter prior to the update: `firmware-backup-USBCANFDxxxxxxxxxxxx.bin`, where the `xx` part is the manufacturer-assigned serial number of your adapter.

> [!CAUTION]
> **Please save the `firmware-backup-USBCANFD<SN>.bin` file!** it's the only way back to the original firmware!

```powershell
PS C:\Users\Test\Downloads\usb-can-fd-files> dir
    Directory: C:\Users\Test\Downloads\usb-can-fd-files
Mode                 LastWriteTime         Length Name
----                 -------------         ------ ----
-a----         12/6/2026   3:22 PM         524288 firmware-backup-USBCANFDxxxxxxxxxxxx.bin
-a----         12/6/2026   4:44 AM          98144 usb-can-fd-rs-1.0.1-gs-usb-cangaroo-compat.bin
-a----         12/6/2026   4:44 AM          98152 usb-can-fd-rs-1.0.1-gs-usb.bin
-a----         12/6/2026   4:44 AM          94264 usb-can-fd-rs-1.0.1-wscanfd.bin
-a----         12/6/2026   5:16 AM        1005056 usb-can-fd-rs-flasher.exe
```

The status command will show the new firmware on the adapter:

```powershell
.\usb-can-fd-rs-flasher.exe status
```
```text
info: found usb-can-fd-rs, gs-usb build, version 1.0.1, serial USBCANFDxxxxxxxxxxxx
```

### 3. **Update this firmware to a new version**
------------------------------------------------

Same as above [Install](#2-install-this-firmware-over-the-stock-firmware) procedure, just that a backup `.bin` file will not be created


### 4. **Restore the original firmware**
----------------------------------------

> [!WARNING]
> You need the `firmware-backup-USBCANFDxxxxxxxxxxxx.bin` which was created in the [install](#2-install-this-firmware-over-the-stock-firmware) step.

```powershell
.\usb-can-fd-rs-flasher.exe restore .\firmware-backup-USBCANFDxxxxxxxxxxxx.bin
```

```text
info: found usb-can-fd-rs, gs-usb build, version 1.0.1, serial USBCANFDxxxxxxxxxxxx
info: sending it to the boot ROM's drive mode
info: waiting for the drive
info: found the drive at F:\
info: writing 100 %
info: written and read back: the flash holds the image
action: unplug the adapter and plug it in again: it then starts its firmware
info: done: the adapter runs the stock firmware
```

Verify:

```powershell
.\usb-can-fd-rs-flasher.exe status
```
```text
info: found the stock firmware
```

## LEDs

**PWR**

| Colour | Description       |
|--------|-------------------|
| red    | the firmware runs |

**SYS**

| Colour | Description                                                          |
|--------|----------------------------------------------------------------------|
| blue   | connected to a USB host                                              |
| off    | not connected, or the host sleeps                                    |
| red    | in the boot ROM for a firmware update, until the new firmware starts |

**CAN1**, **CAN2**, one per channel

| Colour       | Description                                                                        |
|--------------|------------------------------------------------------------------------------------|
| blue         | the channel is up and the bus is fine; briefly off for each frame sent or received |
| red flash    | a problem: a frame dropped, an error on the bus, received frames lost              |
| red          | the controller is error warning or error passive                                   |
| red blinking | the controller is bus-off                                                          |
| off          | the channel is down                                                                |


## Development

**Debugging needs this firmware on the adapter first.** The original firmware turns off the debug port (SWD)
through its code read protection, so a debug probe can't connect while it runs. Some probes offer to "unlock" the
chip (a J-Link does): that erases the whole flash, original firmware included, and the original firmware can't be
got back afterwards unless you saved it. So install this firmware with the flasher first (see
[Installing](#installing)): it saves the original firmware before writing, and this firmware leaves SWD open.
The adapter's serial number is safe either way: it's kept in the EEPROM, which neither an unlock nor an
install touches. Restoring the original firmware later closes SWD again.

The SWD header is J1 on the board (GND, CLK, DIO, 3.3V, RESET, labelled), with no pins fitted: solder or press in
a 5-pin header.

With an SWD debug probe and [probe-rs](https://probe.rs), `cargo run --release` flashes the adapter and shows the firmware's log.
In VSCode, you can also use the "Run" button added by `rust-analyzer` to build, flash, and see debug output in the integrated terminal.

For development, an adapter running this firmware also has a USB DFU interface, which hands it over to the boot ROM's DFU mode (USB ID `1fc9:001e`), where `dfu-util` writes a new image and the ROM starts it at once, no replug
needed:

```sh
tools/scripts/dfu-update.sh                     # builds and writes the default build
tools/scripts/dfu-update.sh --features gs-usb-cangaroo-compat   # any cargo build options
```

It needs `dfu-util`, `lsusb`, `cargo-binutils` (`rust-objcopy`) and the [udev rule](#linux) above. `dfu-util -l` shows the running version and build, e.g. `usb-can-fd-rs DFU 1.0.2 gs-usb (v1.0.2)`. The ending "unable to read DFU status after completion" is harmless: the adapter had already started the new firmware.

## Using it on Linux

Channel 0 (`can0`, if no other CAN interface exists) is the port labelled CAN1 on the case, channel 1 is CAN2.

Linux creates `can0` and `can1` **down, with no bit rate**, every time the adapter is plugged in. Nothing can be sent or received until an interface is up: tools that don't configure interfaces themselves report "Network is down".

```sh
# Classic CAN at 1 Mbit/s; or CAN FD, 1 Mbit/s nominal and 5 Mbit/s data phase:
sudo ip link set can0 up type can bitrate 1000000
sudo ip link set can0 up type can bitrate 1000000 dbitrate 5000000 fd on
# For protocol errors as error frames, add `berr-reporting on` to either command.
# Frames and error frames, on every CAN interface:
candump -e any,0:0,#FFFFFFFF
```

The CAN clock is 60 MHz, and Linux computes the bit timing for the bit rate you ask for (any rate it can reach within 5 %; up to 1 Mbit/s nominal and 5 Mbit/s in the data phase are tested). Add `sample-point 0.875` (and `dsample-point 0.8`) to choose the sample points.

To bring the interfaces up by themselves at every plug, use systemd-networkd, e.g. `/etc/systemd/network/80-usb-can-fd-rs.network`:

```ini
[Match]
Driver=gs_usb

[CAN]
BitRate=1M
SamplePoint=87.5%
# For CAN FD:
# DataBitRate=5M
# DataSamplePoint=80%
# FDMode=yes
```

Then `sudo systemctl enable --now systemd-networkd` (it leaves other interfaces alone when they have no `.network` file; NetworkManager ignores CAN interfaces). `Driver=gs_usb` matches every `gs_usb` adapter; to set only this one, match its serial number instead, e.g. `Property=ID_SERIAL_SHORT=<serial>` (`udevadm info /sys/class/net/can0` shows it).

## CANgaroo

[CANgaroo](https://github.com/Schildkroet/CANgaroo) works with this adapter on Linux with the default build, and on Windows with a build of its own (`usb-can-fd-rs-1.0.1-gs-usb-cangaroo-compat.bin`).

### On Linux

CANgaroo uses the SocketCAN interfaces (`can0`, `can1`), so the default build works. In **Measurement Setup**, for each channel, either:

- **untick "Configured by OS"** (ticked by default when CANgaroo doesn't run as root) and pick the bit rates there:
  CANgaroo then configures the interface when the measurement starts, after asking for your password (`pkexec`); or
- leave it ticked and bring the interfaces up yourself (see [Using it on Linux](#using-it-on-linux)). With the box ticked and the interface down, every frame fails with "Network is down".

Settings that work (**CAN Config** of each channel):

| | Choices that work |
|---|---|
| Bitrate | 10k, 20k, 50k, 83.333k, 100k, 125k, 250k, 500k, 800k, 1M |
| Sample point | 50 %, 62.5 %, 75 %, 87.5 % (at 800k and 1M the nearest reachable, e.g. 86.6 % for 87.5 %) |
| CAN FD data bitrate | 500k, 1M, 2M, 4M, 5M, at least the bitrate (5M runs at a 75 % sample point) |

**Not 8M** in the data phase: a 60 MHz clock can't make 8 Mbit/s, so `ip` refuses it and CANgaroo logs "ip link
configuration failed, interface left down". Both ports of a bus need the same settings, and a frame only goes out
when another node is up to ACK it (with the two ports wired together: both channels in the measurement).

### On Windows

CANgaroo's CandleAPI driver picks bit timings from built-in tables, one per CAN clock, and has none for 60 MHz: it lists no bit rates for this adapter. The feature `gs-usb-cangaroo-compat` runs the CPU at 160 MHz instead of 180 MHz (about 11 % less CPU time), for an 80 MHz CAN clock that CANgaroo knows:

```sh
usb-can-fd-rs-flasher install usb-can-fd-rs-1.0.1-gs-usb-cangaroo-compat.bin
```

That build also leaves out the `GET_STATE` request: CANgaroo 0.7.2 polls it while closing the device and crashes when a trace is stopped. As a result, `ip -details -statistics` on Linux shows no error counters with this build (error frames still carry them). On Linux, use the default build.

Settings that work (**CAN Config** of each channel; the sample points come from CANgaroo's table):

| | Choices that work |
|---|---|
| Bitrate | 10k, 20k, 50k, 100k, 125k, 250k, 500k, 800k, 1M (87 % or 87.5 %). Ignore the entries above 1M: classic CAN stops at 1 Mbit/s |
| CAN FD data bitrate | 1M, 2M, 4M, 5M (80 %, 81.25 % at 5M), at least the bitrate. 8M is offered and within the controller's limits, but untested |

## SavvyCAN

[SavvyCAN](https://github.com/collin80/SavvyCAN) works with this adapter on Linux with the default build, and on Windows with the `gs-usb-cangaroo-compat` build, with fewer features there:

| | Linux (SocketCAN) | Windows (SavvyCAN's `gs_usb` connection) |
|---|---|---|
| Build | default (`gs-usb`) | `gs-usb-cangaroo-compat` |
| Channels | both (one connection each) | CAN1 only |
| CAN FD | yes | no |
| Bus state, protocol errors, dropped frames | yes, as error frames | no: SavvyCAN doesn't show error frames there |

### On Linux

SavvyCAN uses the SocketCAN interfaces through Qt: **Connection → Add New Device Connection → QT SerialBus Devices → `socketcan`**, then `can0` (CAN1) or `can1` (CAN2).

- **Bring the interfaces up first** (see [Using it on Linux](#using-it-on-linux)). SavvyCAN shows the connection as "Connected" even while the interface is down, and nothing is sent or received then.
- The **Speed** field doesn't set the bus's bit rate: the interface keeps the one `ip link` gave it.
- For CAN FD, tick **Enable CAN FD** in the connection's bus details: without it, Linux doesn't pass FD frames to SavvyCAN.

Tested receiving classic and CAN FD frames (64 bytes, with bit rate switch), and error frames.

### On Windows

SavvyCAN's own `gs_usb` connection ("gs_usb (candleLight: CANable, CANtact, …)") talks to the adapter over WinUSB, no driver installation needed. It needs SavvyCAN [V243 or later](https://github.com/collin80/SavvyCAN/releases) (tested: V245, the "QT6 Development Build" of 9 Dec 2026). SavvyCAN's Windows builds need the [Microsoft Visual C++ Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe) (x64).

Like CANgaroo, SavvyCAN picks bit timings from built-in tables (48, 80 and 170 MHz CAN clocks), so with the default build it lists no speeds and doesn't connect. Install the build with the 80 MHz CAN clock (see [CANgaroo, On Windows](#on-windows)):

```sh
usb-can-fd-rs-flasher install usb-can-fd-rs-1.0.1-gs-usb-cangaroo-compat.bin
```

The speeds offered are then 20k to 1M at 62.5, 75 or 87.5 %, all within the controller's limits (500k at 87.5 % tested). SavvyCAN uses only the first channel (CAN1) and classic frames there, and shows received frames only: whether a sent frame was ACKed, the bus state and protocol errors don't reach it (the adapter reports them, SavvyCAN's `gs_usb` connection drops them). The CAN1 LED still shows them (see [LEDs](#leds)).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

## Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as
defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

# usb-can-fd-rs

Open-source firmware for the **Waveshare USB-CAN-FD-B**, a dual-channel isolated USB to CAN FD adapter built around
an NXP LPC54616 (Cortex-M4F). Written in Rust with [Embassy](https://embassy.dev), on
[`lpc54616-hal`](https://github.com/BogdanOlar/lpc54616-hal).

> **Not official software.** This is an independent project, not made, endorsed or supported by Waveshare.
> "Waveshare" is a trademark of its owner, used here only to name the hardware this firmware runs on. Installing it
> replaces the adapter's original firmware; the flasher saves it first, so it can be put back (see
> [Installing](#installing)).

With this firmware the adapter is a **`gs_usb` device**, the protocol of the candleLight adapters:

- **Linux:** the mainline `gs_usb` driver binds to it by itself (USB ID `1d50:606f`). Every SocketCAN tool works
  (`ip link`, `candump`, `cansend`, `cangen`, …); nothing to install out of tree.
- **Windows:** WinUSB binds by itself (MS OS 2.0 descriptors, Windows 8.1 and later), so software that speaks
  `gs_usb` over WinUSB or libusb finds the adapter without a driver installation. Tested with cangaroo (see
  [cangaroo](#cangaroo)). python-can's `gs_usb` interface is supported but not tested on Windows yet.

## What it reports

The goal is that the host can trust what it sees on the bus:

- **Sent frames are echoed only once another node ACKed them.** "ACKed" means at least one node received the frame
  without errors, the strongest guarantee CAN gives.
- **Frames that couldn't be sent are reported**, with the reason, as an error frame just before the frame's echo:
  no ACK within 1 s (`CAN_ERR_TX_TIMEOUT | CAN_ERR_ACK`), bus-off, or a failed one-shot attempt.
- **Bus state changes** (error warning, error passive, bus-off, back to error active, restarted) as error frames,
  with the error counters (TEC, REC). The counters are also in `ip -details -statistics`.
- **Protocol errors** (bit 0, bit 1, stuff, form, CRC, ACK; nominal and data phase) as error frames, when the
  interface has `berr-reporting on`.
- **Lost received frames:** the overflow flag, which Linux turns into an RX-overflow error frame.
- **Timestamps** in microseconds for received frames and echoes (Linux turns hardware timestamps on by itself).

Both channels, CAN FD (bit rate switching, data phase up to 5 Mbit/s tested), listen-only,
loopback and one-shot mode.

## Performance

Both CAN ports wired together, nothing else on the bus, Linux's `gs_usb` driver and raw CAN sockets, median of 3 runs:

| Test | Frames/s |
|---|---|
| Burst, classic 8 bytes, extended IDs, 1 Mbit/s, one direction | 7104 |
| Burst, CAN FD 64 bytes, 1/5 Mbit/s with BRS, one direction | 5882 |
| At most 1 / 2 / 4 / 8 / 10 frames waiting for their echo, classic 8 bytes, standard IDs, 1 Mbit/s | 3714 / 7277 / 7842 / 7931 / 7934 |

The bursts are at the limit of the bus; so are 8 and 10 frames in flight.

## Limitations

These come from the `gs_usb` protocol and the Linux driver, which this firmware uses as they are:

- **A frame that couldn't be sent still counts as sent** in Linux's statistics, and the sending socket gets it back
  as if it had been: `gs_usb` has no way to report a failed transmission. The error frame before its echo is the
  only report; read error frames (`candump -e any,0:0,#FFFFFFFF`) to see it.
- **Bus-off recovery is automatic:** the firmware reports bus-off, drops the frames in flight (each reported as
  above), waits 100 ms, recovers and reports the restart. `ip link set … type can restart` and `restart-ms` aren't
  available (the driver has no restart request).
- An error frame can't say whether a protocol error happened in the nominal or the data phase.
- Internal loopback (`loopback on` with `listen-only on`) is offered, but Linux refuses to send on a listen-only
  interface; external loopback (`loopback on` alone) works.
- Not done yet: hardware filters, timestamps taken by the CAN controller
  (they're taken when the firmware reads the frame, so they jitter by tens of microseconds).

## Installing

No debug probe and no driver needed. The LPC54616's boot ROM can show the adapter's flash as a USB drive (labelled
`CRP DISABLD`, holding one file, `firmware.bin`); writing an image into that file programs the flash. The
**flasher**, a small command-line tool for Linux, Windows and macOS, gets the adapter into that mode, from the
original firmware or any build of this one, backs up a firmware that isn't this one, writes the image and checks it.

From the [releases](../../releases), download the flasher for your system and one firmware image:

| Image | For |
|---|---|
| `usb-can-fd-rs-<version>-gs-usb.bin` | Linux's `gs_usb` driver, python-can, and everything else: **the default** |
| `usb-can-fd-rs-<version>-gs-usb-cangaroo-compat.bin` | cangaroo on Windows (see [cangaroo](#cangaroo)) |
| `usb-can-fd-rs-<version>-wscanfd.bin` | the out-of-tree Linux driver `wscanfd` (see [Builds](#builds)) |

On Linux and macOS the flasher comes as a `.tar.gz`: unpack it (`tar xf usb-can-fd-rs-flasher-…tar.gz`), which gives
the program, `usb-can-fd-rs-flasher`; run it from there as `./usb-can-fd-rs-flasher`. On Windows it's an `.exe`.
`SHA256SUMS` has the checksums of every file. The firmware never writes the chip's EEPROM, where the adapter's serial number is
kept: it stays, and shows up as the USB serial string, so udev can tell two adapters apart.

### With the flasher

Plug in one adapter (only one), then:

```sh
usb-can-fd-rs-flasher install usb-can-fd-rs-1.0.0-gs-usb.bin
```

It says what it finds and does, and asks you to unplug the adapter and plug it in again at the end, which starts
the new firmware. On the way:

- **The original firmware is saved first**, as `firmware-backup-<serial number>.bin` in the current directory. Keep
  that file: it's the only way back to the original firmware (`restore`, below). This project can't give you the
  original firmware.
- The original firmware takes about 5 s to show the drive, and **sometimes hangs on the way** instead (the adapter
  disappears from USB, nothing has been written). The flasher then asks you to unplug and plug in the adapter, and
  tries again.

On **Linux**, the flasher needs access to the adapter: install the udev rule once (or run the flasher as root), then
replug the adapter. It mounts and unmounts the drive through udisks, as desktops do.

```sh
sudo cp tools/udev/70-usb-can-fd-rs.rules /etc/udev/rules.d/ && sudo udevadm control --reload
```

On **Windows** (tested on Windows 10) nothing needs installing for this firmware or for the drive. The **original**
firmware, though, needs a driver before the flasher can see it: without one, Device Manager shows an "Unknown device"
(code 28) and the flasher says "no adapter found". Either install Waveshare's software package, or assign Windows'
own WinUSB driver with [Zadig](https://zadig.akeo.ie): *Options → List All Devices*, pick the device with USB ID
`04D8` `0053` (listed as "Unknown Device"), choose *WinUSB*, *Install Driver*. Both tested. On **macOS** the flasher
hasn't been tested yet. If the flasher can't get the adapter into the drive mode, use `--drive` with a
drive you brought up another way, or install by hand once the drive is there.

Other commands: `status` (what's plugged in), `backup <file>` (save the firmware), `restore <file>`, `drive` (only
bring up the drive), `--help`. The flasher's own [README](tools/flasher/README.md) has the details.

### Updating

The same command with the newer image, or another build: `usb-can-fd-rs-flasher install <image>`. Any build replaces
any other; nothing is backed up then.

### Back to the original firmware

```sh
usb-can-fd-rs-flasher restore firmware-backup-<serial number>.bin
```

It also takes a copy of the drive's `firmware.bin` (528 384 bytes: the flash and 4 KB of zeros).

### By hand

Once the adapter shows the drive (`usb-can-fd-rs-flasher drive`), any file manager can do the rest; tested with
Windows Explorer and KDE's Dolphin:

1. Copy `firmware.bin` from the drive somewhere safe: it's the firmware now on the adapter.
2. Delete `firmware.bin` from the drive, then copy the new image onto the drive. **Don't unplug the adapter between
   these two steps:** deleting the file erases the whole flash, and an adapter with an empty flash no longer
   appears on USB at all; only a debug probe brings it back. If the copy fails, copy again.
3. Eject the drive, unplug the adapter and plug it in again.

### Building from source

You need Rust with the `thumbv7em-none-eabihf` target. Cargo fetches the HAL,
[`lpc54616-hal`](https://crates.io/crates/lpc54616-hal), from crates.io.

```sh
rustup target add thumbv7em-none-eabihf
rustup component add llvm-tools
tools/scripts/build-images.sh                  # the three images, into target/images/
cd tools/flasher && cargo build --release      # the flasher, into tools/flasher/target/<host>/release/
```

With an SWD debug probe and [probe-rs](https://probe.rs), `cargo run --release` flashes the adapter and shows the
firmware's log.

For development, an adapter running this firmware also has a USB DFU interface, which hands it over to the boot
ROM's DFU mode (USB ID `1fc9:001e`), where `dfu-util` writes a new image and the ROM starts it at once, no replug
needed:

```sh
tools/scripts/dfu-update.sh                     # builds and writes the default build
tools/scripts/dfu-update.sh --features gs-usb-cangaroo-compat   # any cargo build options
```

It needs `dfu-util`, `lsusb`, `cargo-binutils` (`rust-objcopy`) and the udev rule above. `dfu-util -l` shows the
running version, e.g. `usb-can-fd-rs DFU 1.0.0 (abda5df)`. The ending "unable to read DFU status after completion"
is harmless: the adapter had already started the new firmware.

## Using it on Linux

Channel 0 (`can0`, if no other CAN interface exists) is the port labelled CAN1 on the case, channel 1 is CAN2.

Linux creates `can0` and `can1` **down, with no bit rate**, every time the adapter is plugged in. Nothing can be sent
or received until an interface is up: tools that don't configure interfaces themselves report "Network is down".

```sh
# Classic CAN at 1 Mbit/s; or CAN FD, 1 Mbit/s nominal and 5 Mbit/s data phase:
sudo ip link set can0 up type can bitrate 1000000
sudo ip link set can0 up type can bitrate 1000000 dbitrate 5000000 fd on
# For protocol errors as error frames, add `berr-reporting on` to either command.
# Frames and error frames, on every CAN interface:
candump -e any,0:0,#FFFFFFFF
```

The CAN clock is 60 MHz, and Linux computes the bit timing for the bit rate you ask for (any rate it can reach
within 5 %; up to 1 Mbit/s nominal and 5 Mbit/s in the data phase are tested). Add `sample-point 0.875` (and
`dsample-point 0.8`) to choose the sample points.

To bring the interfaces up by themselves at every plug, use systemd-networkd, e.g.
`/etc/systemd/network/80-usb-can-fd-rs.network`:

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

Then `sudo systemctl enable --now systemd-networkd` (it leaves other interfaces alone when they have no
`.network` file; NetworkManager ignores CAN interfaces). `Driver=gs_usb` matches every `gs_usb` adapter; to set
only this one, match its serial number instead, e.g. `Property=ID_SERIAL_SHORT=<serial>` (`udevadm info
/sys/class/net/can0` shows it).

## LEDs

| LED | Shows |
|---|---|
| PWR | red: the firmware runs |
| SYS | blue: connected to a USB host; off: not connected, or the host sleeps; red: a firmware update is starting |
| CAN1, CAN2 | the channel: off when it's down; blue when it's up and the bus is fine, briefly off for each frame sent or received; a short red flash for a problem (a frame dropped, an error on the bus, received frames lost); red when the controller is error warning or error passive; red blinking when it's bus-off |

At power-up all four light blue, then red, for a quarter of a second each. `ethtool -p can0` makes the channel's LED
blink blue and red, to find which adapter and port an interface is.

## cangaroo

[cangaroo](https://github.com/Schildkroet/CANgaroo) works with this adapter on Linux with the default build, and on
Windows with a build of its own.

### On Linux

cangaroo uses the SocketCAN interfaces (`can0`, `can1`), so the default build works. In **Measurement Setup**, for
each channel, either:

- **untick "Configured by OS"** (ticked by default when cangaroo doesn't run as root) and pick the bit rates there:
  cangaroo then configures the interface when the measurement starts, after asking for your password (`pkexec`); or
- leave it ticked and bring the interfaces up yourself (see [Using it on Linux](#using-it-on-linux)). With the box
  ticked and the interface down, every frame fails with "Network is down".

Settings that work (**CAN Config** of each channel):

| | Choices that work |
|---|---|
| Bitrate | 10k, 20k, 50k, 83.333k, 100k, 125k, 250k, 500k, 800k, 1M |
| Sample point | 50 %, 62.5 %, 75 %, 87.5 % (at 800k and 1M the nearest reachable, e.g. 86.6 % for 87.5 %) |
| CAN FD data bitrate | 500k, 1M, 2M, 4M, 5M, at least the bitrate (5M runs at a 75 % sample point) |

**Not 8M** in the data phase: a 60 MHz clock can't make 8 Mbit/s, so `ip` refuses it and cangaroo logs "ip link
configuration failed, interface left down". Both ports of a bus need the same settings, and a frame only goes out
when another node is up to ACK it (with the two ports wired together: both channels in the measurement).

### On Windows

cangaroo's CandleAPI driver picks bit timings from built-in tables, one per CAN clock, and has none for 60 MHz: it
lists no bit rates for this adapter. The feature `gs-usb-cangaroo-compat` runs the CPU at 160 MHz instead of 180 MHz
(about 11 % less CPU time), for an 80 MHz CAN clock that cangaroo knows:

```sh
usb-can-fd-rs-flasher install usb-can-fd-rs-1.0.0-gs-usb-cangaroo-compat.bin
```

That build also leaves out the `GET_STATE` request: cangaroo 0.7.2 polls it while closing the device and crashes
when a trace is stopped. As a result, `ip -details -statistics` on Linux shows no error counters with this build
(error frames still carry them). On Linux, use the default build.

Settings that work (**CAN Config** of each channel; the sample points come from cangaroo's table):

| | Choices that work |
|---|---|
| Bitrate | 10k, 20k, 50k, 100k, 125k, 250k, 500k, 800k, 1M (87 % or 87.5 %). Ignore the entries above 1M: classic CAN stops at 1 Mbit/s |
| CAN FD data bitrate | 1M, 2M, 4M, 5M (80 %, 81.25 % at 5M), at least the bitrate. 8M is offered and within the controller's limits, but untested |

## Builds

One host interface per build, chosen by a cargo feature:

| Feature | Host side |
|---|---|
| `gs-usb` (default) | `gs_usb`, USB ID `1d50:606f` |
| `gs-usb-cangaroo-compat` | `gs-usb` for cangaroo on Windows (see above) |
| `wscanfd` | an out-of-tree Linux driver, `wscanfd`; USB ID `04d8:0053`. Build with `--no-default-features --features wscanfd` |
| `prof` (with any of the above) | logs CPU time per task and interrupt once a second, for development |

## Tests

- Protocol code, on the host:
  `rustc --edition 2024 --test src/gs_usb/proto.rs -o target/gs-usb-proto-test && target/gs-usb-proto-test`
  (and the same for `src/wscanfd/proto.rs`).
- On the adapter, through Linux's `gs_usb` driver, with the two CAN ports wired together and nothing else on the
  bus: `sudo python3 tools/scripts/gs_usb_test.py` (frames both ways, timestamps, unACKed frames, one-shot, loopback,
  listen-only, protocol errors, bursts; `bench` runs the benchmark above).

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

## Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as
defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

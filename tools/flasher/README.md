# usb-can-fd-rs-flasher

Installs [usb-can-fd-rs](../../README.md) on a Waveshare USB-CAN-FD-B over USB, updates it, backs up the adapter's
firmware or puts it back. No debug probe and no driver for the update itself (on Windows, the original firmware
needs one before the tool can see it: see [Windows](#windows)): the tool sends the adapter to its boot ROM's drive
mode, where the flash shows up as a file, `firmware.bin`, on a USB drive labelled `CRP DISABLD`, and writes the
image into that file.

It works from whatever the adapter runs: the original firmware, any build of usb-can-fd-rs, or the boot ROM's drive
mode already. Prebuilt binaries for Linux (x86_64, static), Windows (x86_64) and macOS (Apple silicon and Intel) are
on the project's [releases](https://github.com/BogdanOlar/usb-can-fd-rs/releases) page, next to the firmware images:
a `.tar.gz` for Linux and macOS (it keeps the program executable; `tar xf` it), a `.zip` for Windows. Each holds the
program, `usb-can-fd-rs-flasher` (`usb-can-fd-rs-flasher.exe` on Windows).

## Commands

| Command           | What it does                                                                                               |
|-------------------|------------------------------------------------------------------------------------------------------------|
| `status`          | shows what's plugged in                                                                                    |
| `install <image>` | writes a build of usb-can-fd-rs (a `.bin` file)                                                            |
| `restore <file>`  | writes any image, e.g. the backup of the original firmware, or a build of usb-can-fd-rs                    |
| `backup <file>`   | saves the adapter's firmware into a file                                                                   |
| `drive`           | only brings up the drive, to copy a file by hand                                                           |
| `--drive <dir>`   | with any command: uses a drive that's already mounted at `<dir>` instead of looking for the adapter on USB |

Plug in only one adapter: with two the tool stops, since it can't tell which one is meant.

`install` and `restore`:

1. find the adapter and send it to the drive mode. The original firmware takes about 5 s, and sometimes hangs on
   the way (the adapter leaves USB and the drive never appears; nothing has been written): the tool then asks you to
   unplug and plug in the adapter, and tries again, up to three times;
2. find the drive (and mount it on Linux);
3. if the adapter runs a firmware other than usb-can-fd-rs, save it as `firmware-backup-<serial number>.bin` in the
   current directory (`-2`, `-3`, … if that file exists). **Keep it:** it's the only way back to that firmware;
4. write the image, padded to the whole flash (512 KB) with erased bytes, then read the flash back and compare; on a
   mismatch, write once more;
5. unmount or eject the drive and ask you to unplug and plug in the adapter, which starts the new firmware; then wait
   up to two minutes and say what came back.

`install` takes only builds of usb-can-fd-rs, with the code read protection word open (`0xFFFFFFFF`); `restore`
takes any image, and also a copy of the drive's `firmware.bin` (528 384 bytes: the flash and 4 KB of zeros). Both
refuse a file the boot ROM wouldn't start (wrong vector checksum, stack outside RAM, a handler past the end of the
file, which also catches most cut-off downloads) and ELF files: an adapter with an image the ROM won't start
disappears from USB, and only a debug probe brings it back.

## Platforms

### Linux 

The tool needs access to the adapter's USB device: install the project's udev rule once, then replug the adapter.

```sh
sudo cp tools/udev/70-usb-can-fd-rs.rules /etc/udev/rules.d/ && sudo udevadm control --reload
```

It finds the drive by its disk model ("LPC MCU IFLASH") and mounts and unmounts it with `udisksctl`, as desktops do.

### Windows 

`usb-can-fd-rs` and the drive need no driver. The **original firmware** needs one
before the tool can see it at all: without it, Device Manager shows an "Unknown device" (code 28) and the tool says
"no adapter found". Either install Waveshare's software package, or assign Windows' own WinUSB driver with
[Zadig](https://zadig.akeo.ie): *Options → List All Devices*, pick the device with USB ID `04D8` `0053`, choose
*WinUSB*, *Install Driver*. Both work. The drive is found by its label.

While it runs, the tool keeps Windows' AutoPlay from reacting to the drive (no Explorer window pops up), except
with `drive`, where you copy the file by hand. To stop
AutoPlay for drives copied to by hand: *Settings → Devices → AutoPlay → Removable drive →* "Take no action".

Tested on Windows 10.

### macOS 

Not tested. The drive is expected at `/Volumes/CRP DISABLD` and is ejected with `diskutil`.

## How the image is written

The tool writes **in place** over `firmware.bin`, in 4 KB blocks, in order, bypassing the OS's cache (`O_DIRECT` on
Linux, `F_NOCACHE` on macOS, unbuffered write-through on Windows), and reads back the same way, so what it reads is
the flash and what it writes is in the flash when the call returns. It never deletes the file: deleting it erases the
whole flash at once, and an adapter unplugged in that state has no firmware and no longer shows up on USB.

If a write fails or the read-back doesn't match, **don't unplug the adapter**: run the tool again (with `--drive`, if
the adapter is still in the drive mode).

How the adapter gets to the drive mode:

| The adapter runs | USB ID | How |
|---|---|---|
| usb-can-fd-rs, `gs-usb` builds | `1d50:606f` | vendor request 1 (`ENTER_DRIVE`) to its DFU interface (interface 1) |
| usb-can-fd-rs, `wscanfd` builds | `04d8:0053` | the same; the DFU interface tells it from the original firmware |
| the original firmware | `04d8:0053` | its command to enter the boot ROM's update mode (0x8006), on interface 0 |
| the boot ROM's drive mode | `1fc9:001c` | nothing to do |
| the boot ROM's DFU mode | `1fc9:001e` | not handled: replug the adapter (or finish with `dfu-util`) |

## Building

```sh
cargo build --release    # into target/<host>/release/
```

This directory's `.cargo/config.toml` builds for the host (`target = "host-tuple"`): the firmware's own config, two
levels up, builds for the microcontroller. On Windows the C runtime is linked statically, so the `.exe` runs without
the Visual C++ runtime installed. `cargo test` runs the unit tests.

## License

MIT OR Apache-2.0, as the rest of the project.

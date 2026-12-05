#!/bin/sh
# Builds the firmware and writes it to the adapter over USB, without a debug probe: the running firmware hands over
# to the boot ROM's DFU mode (DFU_DETACH), dfu-util writes the image, and the ROM starts it.
#
# Usage: tools/scripts/dfu-update.sh [cargo build options], e.g. `--features gs-usb-cangaroo-compat`, or
# `--no-default-features --features wscanfd`. Any build can replace any other: the USB ID dfu-util looks for is the
# one the adapter has now (1d50:606f with a gs-usb build, 04d8:0053 with a wscanfd build, or 1fc9:001e if it is
# already in the ROM's DFU mode).
# Needs dfu-util, lsusb, cargo-binutils (`rust-objcopy`) and tools/udev/70-usb-can-fd-rs.rules (or root). The stock
# firmware (also 04d8:0053) has no DFU interface: flash that board with a probe.
set -eu
cd "$(dirname "$0")/../.."
cargo build --release "$@"
rust-objcopy -O binary target/thumbv7em-none-eabihf/release/usb-can-fd-rs target/firmware.bin

rom=1fc9:001e
found=""
for id in 1d50:606f 04d8:0053 $rom; do
    if lsusb -d "$id" >/dev/null 2>&1; then
        found="$found $id"
    fi
done
case "$found" in
    " $rom") device="$rom" ;;
    " 1d50:606f" | " 04d8:0053") device="${found# },$rom" ;;
    "") echo "dfu-update: no adapter found (1d50:606f, 04d8:0053 or $rom)" >&2; exit 1 ;;
    *) echo "dfu-update: more than one adapter found:$found; unplug the others" >&2; exit 1 ;;
esac
dfu-util -d "$device" -a 0 -D target/firmware.bin

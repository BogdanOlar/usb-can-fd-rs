#!/bin/sh
# Builds the firmware and writes it to the adapter over USB, without a debug probe: the running firmware hands over
# to the boot ROM's DFU mode (DFU_DETACH), dfu-util writes the image, and the ROM starts it.
#
# Usage: scripts/dfu-update.sh [cargo build options], e.g. `--features gs-usb-cangaroo-compat`.
# Needs dfu-util, cargo-binutils (`rust-objcopy`) and udev/70-usb-can-fd-rs.rules (or root). Only for firmware
# that has the DFU interface (the gs-usb builds); otherwise flash with a probe.
set -eu
cd "$(dirname "$0")/.."
cargo build --release "$@"
rust-objcopy -O binary target/thumbv7em-none-eabihf/release/waveshare-usb-can-fd-rs target/firmware.bin
dfu-util -d 1d50:606f,1fc9:001e -a 0 -D target/firmware.bin

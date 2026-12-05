#!/bin/sh
# Builds the firmware images a release ships, as raw binaries for the boot ROM's drive (tools/flasher) or dfu-util,
# into target/images/: usb-can-fd-rs-<version>-<build>.bin for the gs-usb, gs-usb-cangaroo-compat and wscanfd
# builds. Needs the llvm-tools rustup component (`rustup component add llvm-tools`).
set -eu
cd "$(dirname "$0")/../.."
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
host=$(rustc -vV | sed -n 's/^host: //p')
objcopy="$(rustc --print sysroot)/lib/rustlib/$host/bin/llvm-objcopy"
elf=target/thumbv7em-none-eabihf/release/usb-can-fd-rs
out=target/images
mkdir -p "$out"
build() {
    name=$1
    shift
    cargo build --release "$@"
    "$objcopy" -O binary "$elf" "$out/usb-can-fd-rs-$version-$name.bin"
}
build gs-usb
build gs-usb-cangaroo-compat --features gs-usb-cangaroo-compat
build wscanfd --no-default-features --features wscanfd
ls -l "$out"

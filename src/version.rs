//! The firmware's version: the crate's (`Cargo.toml`), and the git commit it was built from (`build.rs`).

/// The version, e.g. "1.0.0".
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// `git describe` of the build, e.g. "075467a" or "075467a-dirty"; "unknown" without git.
pub const GIT: &str = env!("GIT_DESCRIBE");
/// The build, named after its host-interface feature: "gs-usb", "gs-usb-cangaroo-compat" or "wscanfd". The DFU
/// interface's name carries it, so host tools (the flasher, `dfu-util -l`) can tell builds with the same USB ID apart.
#[cfg(feature = "gs-usb-cangaroo-compat")]
#[macro_export]
macro_rules! build_name {
    () => {
        "gs-usb-cangaroo-compat"
    };
}
#[cfg(all(feature = "gs-usb", not(feature = "gs-usb-cangaroo-compat")))]
#[macro_export]
macro_rules! build_name {
    () => {
        "gs-usb"
    };
}
#[cfg(all(feature = "wscanfd", not(feature = "gs-usb")))]
#[macro_export]
macro_rules! build_name {
    () => {
        "wscanfd"
    };
}
/// The build's name, e.g. "gs-usb".
pub const BUILD: &str = crate::build_name!();

/// The version as USB bcdDevice: 0xJJMN for JJ.M.N (major in two BCD digits, minor and patch in one each), so
/// tools show 1.0.0 as "1.00" and 1.2.3 as "1.23". (`wscanfd` keeps the stock device's 1.00.)
#[cfg(feature = "gs-usb")]
pub const BCD_DEVICE: u16 = {
    let major = parse(env!("CARGO_PKG_VERSION_MAJOR"));
    let minor = parse(env!("CARGO_PKG_VERSION_MINOR"));
    let patch = parse(env!("CARGO_PKG_VERSION_PATCH"));
    assert!(
        major <= 99 && minor <= 9 && patch <= 9,
        "the version doesn't fit bcdDevice"
    );
    ((major / 10) << 12) | ((major % 10) << 8) | (minor << 4) | patch
};

#[cfg(feature = "gs-usb")]
const fn parse(s: &str) -> u16 {
    let b = s.as_bytes();
    let mut v = 0u16;
    let mut i = 0;
    while i < b.len() {
        assert!(b[i].is_ascii_digit());
        v = v * 10 + (b[i] - b'0') as u16;
        i += 1;
    }
    v
}

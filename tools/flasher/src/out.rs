//! The tool's messages, each with a prefix that says what it is (as rustup does): `info:` for progress and results,
//! `action:` where the user has to do something, `warning:`, `error:` and `help:` (the last three on stderr).
//! Colours only on a terminal (`anstream` strips them otherwise, and handles Windows consoles).

use std::fmt::Display;
use std::io::{IsTerminal, Write};

use anstyle::{AnsiColor, Style};

const INFO: Style = AnsiColor::Green.on_default().bold();
const ACTION: Style = AnsiColor::Cyan.on_default().bold();
const WARNING: Style = AnsiColor::Yellow.on_default().bold();
const ERROR: Style = AnsiColor::Red.on_default().bold();
const HELP: Style = Style::new().bold();

/// Progress or a result.
pub fn info(msg: impl Display) {
    anstream::println!("{INFO}info{INFO:#}: {msg}");
}

/// A step the user has to take (unplug, plug in), so it stands out from the progress lines.
pub fn action(msg: impl Display) {
    anstream::println!("{ACTION}action{ACTION:#}: {msg}");
}

/// Something went wrong, but the tool goes on.
pub fn warning(msg: impl Display) {
    let _ = std::io::stdout().flush();
    anstream::eprintln!("{WARNING}warning{WARNING:#}: {msg}");
}

/// The run failed.
pub fn error(msg: impl Display) {
    let _ = std::io::stdout().flush();
    anstream::eprintln!("{ERROR}error{ERROR:#}: {msg}");
}

/// How to get past an error, after it.
pub fn help(msg: impl Display) {
    anstream::eprintln!("{HELP}help{HELP:#}: {msg}");
}

/// A progress line updated in place (`info: writing  42 %`), on a terminal only; [`Progress::done`] ends it.
pub struct Progress {
    what: &'static str,
    shown: Option<usize>,
    tty: bool,
}

impl Progress {
    pub fn new(what: &'static str) -> Self {
        Self {
            what,
            shown: None,
            tty: std::io::stdout().is_terminal(),
        }
    }

    /// Shows `pct` percent if it changed.
    pub fn set(&mut self, pct: usize) {
        if !self.tty || self.shown == Some(pct) {
            return;
        }
        self.shown = Some(pct);
        anstream::print!("\r{INFO}info{INFO:#}: {} {pct:3} %", self.what);
        let _ = std::io::stdout().flush();
    }

    /// Ends the line.
    pub fn done(self) {
        if self.shown.is_some() {
            anstream::println!();
        }
    }
}

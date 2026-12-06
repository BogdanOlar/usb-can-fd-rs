//! The tool's messages, in cargo's style: a status word right-aligned in 12 columns, then the message; `warning:` and
//! `error:` lines on stderr. Colours only on a terminal (`anstream` strips them otherwise, and handles Windows
//! consoles).

use std::fmt::Display;
use std::io::{IsTerminal, Write};

use anstyle::{AnsiColor, Style};

/// Progress and results.
const STATUS: Style = AnsiColor::Green.on_default().bold();
/// Something the user has to do now.
const ACTION: Style = AnsiColor::Cyan.on_default().bold();
const WARNING: Style = AnsiColor::Yellow.on_default().bold();
const ERROR: Style = AnsiColor::Red.on_default().bold();

/// Progress or a result: `       Found usb-can-fd-rs, …`.
pub fn status(word: &str, msg: impl Display) {
    anstream::println!("{STATUS}{word:>12}{STATUS:#} {msg}");
}

/// A step the user has to take (unplug, plug in), so it stands out from the progress lines.
pub fn action(word: &str, msg: impl Display) {
    anstream::println!("{ACTION}{word:>12}{ACTION:#} {msg}");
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

/// A progress line updated in place (`     Writing  42 %`), on a terminal only; [`Progress::done`] ends it.
pub struct Progress {
    word: &'static str,
    shown: Option<usize>,
    tty: bool,
}

impl Progress {
    pub fn new(word: &'static str) -> Self {
        Self {
            word,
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
        anstream::print!("\r{STATUS}{:>12}{STATUS:#} {pct:3} %", self.word);
        let _ = std::io::stdout().flush();
    }

    /// Ends the line.
    pub fn done(self) {
        if self.shown.is_some() {
            anstream::println!();
        }
    }
}

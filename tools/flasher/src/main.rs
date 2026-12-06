//! Installs usb-can-fd-rs on a Waveshare USB-CAN-FD-B over USB, updates it, or puts the stock firmware back. No
//! debug probe and no driver: the adapter is sent to its boot ROM's drive mode (USB mass storage), and the image is
//! written into the drive's `firmware.bin`, which is the flash.

mod adapter;
#[cfg(windows)]
mod autoplay;
mod drive;
mod image;
mod out;
mod stock;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use drive::Drive;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// Use the boot ROM's drive mounted here instead of finding the adapter on USB (it must already be in the drive
    /// mode).
    #[arg(long, global = true, value_name = "DIR")]
    drive: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Show the adapter's state.
    Status,
    /// Write a build of usb-can-fd-rs (a .bin file). A firmware other than usb-can-fd-rs (the stock one) is backed
    /// up first, into the current directory.
    Install { image: PathBuf },
    /// Write any image, e.g. the stock firmware's backup.
    Restore { image: PathBuf },
    /// Save the adapter's firmware into a file.
    Backup { file: PathBuf },
    /// Only send the adapter to the boot ROM's drive mode, to copy a file by hand.
    Drive,
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        out::error(format!("{e:#}"));
        if let (Some(_), Some(help)) = (e.downcast_ref::<adapter::NotFound>(), adapter::NOT_FOUND_HELP) {
            out::help(help);
        }
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    // The boot ROM's drive appears during most commands: keep Windows' AutoPlay from opening it. Not for `drive`,
    // where the user copies a file by hand: there AutoPlay may open the drive for them.
    #[cfg(windows)]
    let _autoplay = (!matches!(cli.command, Command::Drive)).then(autoplay::block);
    match cli.command {
        Command::Status => {
            match adapter::find()? {
                Some(s) => out::info(format!("found {}", adapter::describe(&s))),
                None => bail!(adapter::NotFound),
            }
            Ok(())
        }
        Command::Drive => {
            let drive = open_drive(cli.drive.as_deref())?.0;
            out::action(format!(
                "write the image over firmware.bin in {}, or delete firmware.bin and copy the image there",
                drive.dir.display()
            ));
            out::warning("don't unplug the adapter in between: with firmware.bin deleted, the flash is empty");
            Ok(())
        }
        Command::Backup { file } => {
            let drive = open_drive(cli.drive.as_deref())?.0;
            let flash = drive.read(image::FLASH_SIZE)?;
            write_new(&file, &flash)?;
            out::info(format!("saved the flash into {}", file.display()));
            finish(drive)
        }
        Command::Install { image } => {
            let img = load(&image)?;
            if !image::is_ours(&img) {
                bail!(
                    "{} isn't a build of usb-can-fd-rs (use `restore` for other images)",
                    image.display()
                );
            }
            if image::ecrp(&img) != image::ECRP_OPEN {
                bail!("{}: its code read protection word isn't 0xFFFFFFFF", image.display());
            }
            write_image(cli.drive.as_deref(), &img)
        }
        Command::Restore { image } => {
            let img = load(&image)?;
            let ecrp = image::ecrp(&img);
            if ecrp != image::ECRP_OPEN {
                out::warning(format!(
                    "this image's code read protection word is {ecrp:#010x}: it may close the debug port (SWD)"
                ));
            }
            write_image(cli.drive.as_deref(), &img)
        }
    }
}

fn load(path: &Path) -> Result<Vec<u8>> {
    let file = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    image::load(&file).with_context(|| format!("{}", path.display()))
}

/// The drive, and the adapter's serial number when it told it.
fn open_drive(dir: Option<&Path>) -> Result<(Drive, Option<String>)> {
    if let Some(dir) = dir {
        return Ok((Drive::at(dir)?, None));
    }
    let serial = adapter::enter_drive()?;
    out::info("waiting for the drive");
    let d = Drive::find(Duration::from_secs(20))?;
    out::info(format!("found the drive at {}", d.dir.display()));
    Ok((d, serial))
}

/// Writes `data` into a file that doesn't exist yet.
fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    Ok(())
}

/// Saves a firmware that isn't usb-can-fd-rs before it's overwritten.
fn back_up(flash: &[u8], serial: Option<&str>) -> Result<()> {
    let name = format!("firmware-backup-{}", serial.unwrap_or("adapter"));
    let mut path = PathBuf::from(format!("{name}.bin"));
    for i in 2.. {
        if !path.exists() {
            break;
        }
        path = PathBuf::from(format!("{name}-{i}.bin"));
    }
    write_new(&path, flash)?;
    out::info(format!(
        "saved the adapter's firmware into {}: keep it, it puts that firmware back (`restore`)",
        path.display()
    ));
    Ok(())
}

fn write_image(dir: Option<&Path>, img: &[u8]) -> Result<()> {
    let (drive, serial) = open_drive(dir)?;
    let new = image::padded(img);
    let old = drive.read(image::FLASH_SIZE)?;
    if old == new {
        out::info("this image is already on the adapter: nothing written");
        return finish(drive);
    }
    if !image::is_ours(&old) && old.iter().any(|&b| b != 0xFF) {
        back_up(&old, serial.as_deref())?;
    }
    for attempt in 1..=2 {
        let mut progress = out::Progress::new("writing");
        drive.write(&new, |n| progress.set(n * 100 / new.len()))?;
        progress.done();
        if drive.read(image::FLASH_SIZE)? == new {
            out::info("written and read back: the flash holds the image");
            return finish(drive);
        }
        if attempt == 1 {
            out::warning("the flash doesn't match the image; writing again");
        }
    }
    bail!(
        "the flash doesn't hold the image. Don't unplug the adapter: run this again (with --drive {})",
        drive.dir.display()
    )
}

fn finish(drive: Drive) -> Result<()> {
    drive.release()?;
    out::action("unplug the adapter and plug it in again: it then starts its firmware");
    match adapter::wait_for_firmware(Duration::from_secs(120))? {
        Some(s) => out::info(format!("done: the adapter runs {s}")),
        None => out::warning("the adapter hasn't come back in 2 minutes; run `status` once it's plugged in"),
    }
    Ok(())
}

//! Installs usb-can-fd-rs on a Waveshare USB-CAN-FD-B over USB, updates it, or puts the stock firmware back. No
//! debug probe and no driver: the adapter is sent to its boot ROM's drive mode (USB mass storage), and the image is
//! written into the drive's `firmware.bin`, which is the flash.

mod adapter;
mod drive;
mod image;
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
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Status => {
            match adapter::find()? {
                Some(s) => println!("{}", adapter::describe(&s)),
                None => println!("no adapter found{}", adapter::NOT_FOUND_HINT),
            }
            Ok(())
        }
        Command::Drive => {
            let drive = open_drive(cli.drive.as_deref())?.0;
            println!(
                "The drive is at {}. Write the image over firmware.bin, or delete firmware.bin and copy the image \
                 there; don't unplug the adapter in between: with firmware.bin deleted the flash is empty.",
                drive.dir.display()
            );
            Ok(())
        }
        Command::Backup { file } => {
            let drive = open_drive(cli.drive.as_deref())?.0;
            let flash = drive.read(image::FLASH_SIZE)?;
            write_new(&file, &flash)?;
            println!("Saved the flash into {}.", file.display());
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
                println!(
                    "Note: this image's code read protection word is {ecrp:#010x}: it may close the debug port (SWD)."
                );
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
    println!("Waiting for the drive...");
    let d = Drive::find(Duration::from_secs(20))?;
    println!("Drive at {}.", d.dir.display());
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
    println!(
        "Saved the adapter's firmware into {}: keep it, it puts that firmware back (`restore`).",
        path.display()
    );
    Ok(())
}

fn write_image(dir: Option<&Path>, img: &[u8]) -> Result<()> {
    let (drive, serial) = open_drive(dir)?;
    let new = image::padded(img);
    let old = drive.read(image::FLASH_SIZE)?;
    if old == new {
        println!("This image is already on the adapter: nothing written.");
        return finish(drive);
    }
    if !image::is_ours(&old) && old.iter().any(|&b| b != 0xFF) {
        back_up(&old, serial.as_deref())?;
    }
    for attempt in 1..=2 {
        let mut shown = usize::MAX;
        drive.write(&new, |n| {
            let pct = n * 100 / new.len();
            if pct != shown {
                shown = pct;
                print!("\rWriting: {pct:3} %");
                let _ = std::io::stdout().flush();
            }
        })?;
        println!();
        if drive.read(image::FLASH_SIZE)? == new {
            println!("Written and read back: the flash holds the image.");
            return finish(drive);
        }
        println!(
            "The flash doesn't match the image{}",
            if attempt == 1 { "; writing again." } else { "." }
        );
    }
    bail!(
        "the flash doesn't hold the image. Don't unplug the adapter: run this again (with --drive {})",
        drive.dir.display()
    )
}

fn finish(drive: Drive) -> Result<()> {
    drive.release()?;
    println!("Unplug the adapter and plug it in again: it then starts its firmware.");
    match adapter::wait_for_firmware(Duration::from_secs(120))? {
        Some(s) => println!("Back: {s}."),
        None => println!("The adapter hasn't come back in 2 minutes; run `status` once it's plugged in."),
    }
    Ok(())
}

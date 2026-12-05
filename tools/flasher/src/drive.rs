//! The boot ROM's drive: finding it, reading and writing its `firmware.bin`.
//!
//! The file is the flash. The image is written **in place** over the file (no delete, no new file): deleting the file
//! erases the whole flash at once, and an adapter unplugged then has no firmware and no longer appears on USB. Every
//! read and write bypasses the OS's cache (whole 4 KB blocks, in order), so what's read is the flash and what's
//! written reaches it before the call returns.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

/// The drive's volume label.
pub const LABEL: &str = "CRP DISABLD";
/// The file holding the flash.
const FILE: &str = "firmware.bin";
/// One write or read: a multiple of every sector size the direct I/O paths need.
const BLOCK: usize = 4096;

/// A buffer aligned for direct I/O.
#[repr(C, align(4096))]
#[derive(Clone, Copy)]
struct Block([u8; BLOCK]);

/// The mounted drive.
pub struct Drive {
    /// Where it's mounted.
    pub dir: PathBuf,
    /// Linux: the block device, when this tool mounted it or should unmount it.
    #[allow(dead_code)]
    device: Option<PathBuf>,
}

impl Drive {
    pub fn file(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    /// A drive the user mounted and named.
    pub fn at(dir: &Path) -> Result<Self> {
        let d = Drive {
            dir: dir.to_owned(),
            device: None,
        };
        if !d.file().is_file() {
            bail!("{} has no {FILE}: not the boot ROM's drive", dir.display());
        }
        Ok(d)
    }

    /// Waits for the boot ROM's drive and mounts it if the OS hasn't.
    pub fn find(timeout: Duration) -> Result<Self> {
        let end = Instant::now() + timeout;
        loop {
            if let Some(d) = platform::find()? {
                return Ok(d);
            }
            if Instant::now() >= end {
                bail!(
                    "the adapter is in the boot ROM's drive mode, but no drive labelled \"{LABEL}\" was found: \
                     mount it and run again with --drive <where it's mounted>"
                );
            }
            sleep(Duration::from_millis(500));
        }
    }

    fn open(&self, write: bool) -> Result<File> {
        let mut o = OpenOptions::new();
        o.read(true).write(write);
        platform::uncached(&mut o);
        let f = o
            .open(self.file())
            .with_context(|| format!("opening {}", self.file().display()))?;
        platform::uncached_file(&f)?;
        Ok(f)
    }

    /// Reads `len` bytes of the flash (a multiple of [`BLOCK`]).
    pub fn read(&self, len: usize) -> Result<Vec<u8>> {
        assert!(len.is_multiple_of(BLOCK));
        let mut f = self.open(false)?;
        let mut buf = vec![Block([0; BLOCK]); len / BLOCK];
        for b in &mut buf {
            f.read_exact(&mut b.0)
                .with_context(|| format!("reading {}", self.file().display()))?;
        }
        Ok(buf.iter().flat_map(|b| b.0).collect())
    }

    /// Writes `image` (a multiple of [`BLOCK`]) over the file from its start, calling `progress` with the bytes
    /// written so far.
    pub fn write(&self, image: &[u8], mut progress: impl FnMut(usize)) -> Result<()> {
        assert!(image.len().is_multiple_of(BLOCK));
        let mut f = self.open(true)?;
        f.seek(SeekFrom::Start(0))?;
        let mut b = Block([0; BLOCK]);
        for (i, chunk) in image.chunks(BLOCK).enumerate() {
            b.0.copy_from_slice(chunk);
            f.write_all(&b.0)
                .with_context(|| format!("writing {}", self.file().display()))?;
            progress((i + 1) * BLOCK);
        }
        f.sync_all().context("flushing the drive")?;
        Ok(())
    }

    /// Unmounts or ejects the drive where the OS allows it, so the user may unplug.
    pub fn release(self) -> Result<()> {
        platform::release(&self)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::fs;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use anyhow::{Context, Result, bail};

    use super::Drive;

    pub fn uncached(o: &mut fs::OpenOptions) {
        o.custom_flags(libc::O_DIRECT);
    }

    pub fn uncached_file(_: &fs::File) -> Result<()> {
        Ok(())
    }

    /// The boot ROM's disk: a whole disk (no partitions) whose model is "LPC MCU IFLASH".
    fn block_device() -> Option<PathBuf> {
        for e in fs::read_dir("/sys/block").ok()?.flatten() {
            let model = fs::read_to_string(e.path().join("device/model")).unwrap_or_default();
            if model.trim() == "LPC MCU IFLASH" {
                return Some(Path::new("/dev").join(e.file_name()));
            }
        }
        None
    }

    /// `\040` and friends in /proc/self/mountinfo.
    fn unescape(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\'
                && i + 3 < b.len()
                && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 4], 8)
            {
                out.push(v);
                i += 4;
                continue;
            }
            out.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn mount_point(dev: &Path) -> Option<PathBuf> {
        let info = fs::read_to_string("/proc/self/mountinfo").ok()?;
        for line in info.lines() {
            let (left, right) = line.split_once(" - ")?;
            let source = right.split(' ').nth(1)?;
            if Path::new(source) == dev {
                return left.split(' ').nth(4).map(|m| PathBuf::from(unescape(m)));
            }
        }
        None
    }

    pub fn find() -> Result<Option<Drive>> {
        let Some(dev) = block_device() else { return Ok(None) };
        if !dev.exists() {
            return Ok(None);
        }
        if mount_point(&dev).is_none() {
            // The desktop may be mounting it right now; udisks says so, and then it's there.
            let _ = Command::new("udisksctl")
                .args(["mount", "--no-user-interaction", "-b"])
                .arg(&dev)
                .output();
        }
        match mount_point(&dev) {
            Some(dir) => Ok(Some(Drive { dir, device: Some(dev) })),
            None => Ok(None),
        }
    }

    pub fn release(d: &Drive) -> Result<()> {
        let Some(dev) = &d.device else { return Ok(()) };
        let out = Command::new("udisksctl")
            .args(["unmount", "--no-user-interaction", "-b"])
            .arg(dev)
            .output()
            .context("running udisksctl")?;
        if !out.status.success() {
            bail!(
                "unmounting {}: {}",
                dev.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::fs;
    use std::os::fd::AsRawFd;
    use std::path::Path;
    use std::process::Command;

    use anyhow::{Result, bail};

    use super::{Drive, LABEL};

    pub fn uncached(_: &mut fs::OpenOptions) {}

    pub fn uncached_file(f: &fs::File) -> Result<()> {
        // SAFETY: a plain fcntl on an open descriptor.
        if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1) } == -1 {
            bail!("F_NOCACHE: {}", std::io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn find() -> Result<Option<Drive>> {
        let dir = Path::new("/Volumes").join(LABEL);
        Ok(dir.join(super::FILE).is_file().then_some(Drive { dir, device: None }))
    }

    pub fn release(d: &Drive) -> Result<()> {
        let out = Command::new("diskutil").arg("eject").arg(&d.dir).output()?;
        if !out.status.success() {
            bail!(
                "ejecting {}: {}",
                d.dir.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }
}

#[cfg(windows)]
mod platform {
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::PathBuf;

    use anyhow::Result;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH, GetLogicalDrives, GetVolumeInformationW,
    };

    use super::{Drive, LABEL};

    pub fn uncached(o: &mut fs::OpenOptions) {
        o.custom_flags(FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH);
    }

    pub fn uncached_file(_: &fs::File) -> Result<()> {
        Ok(())
    }

    pub fn find() -> Result<Option<Drive>> {
        // SAFETY: no arguments.
        let mask = unsafe { GetLogicalDrives() };
        for i in 0..26u8 {
            if mask & (1 << i) == 0 {
                continue;
            }
            let root = format!("{}:\\", (b'A' + i) as char);
            let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
            let mut label = [0u16; 64];
            // SAFETY: `wide` is NUL-terminated, `label` has the length given; the other outputs aren't asked for.
            let ok = unsafe {
                GetVolumeInformationW(
                    wide.as_ptr(),
                    label.as_mut_ptr(),
                    label.len() as u32,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    0,
                )
            };
            if ok == 0 {
                continue;
            }
            let n = label.iter().position(|&c| c == 0).unwrap_or(label.len());
            if String::from_utf16_lossy(&label[..n]) == LABEL {
                let dir = PathBuf::from(root);
                if dir.join(super::FILE).is_file() {
                    return Ok(Some(Drive { dir, device: None }));
                }
            }
        }
        Ok(None)
    }

    /// Nothing to do: every write went straight to the device.
    pub fn release(_: &Drive) -> Result<()> {
        Ok(())
    }
}

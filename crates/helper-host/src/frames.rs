//! The frame exchange file: pixels shared between FilmCraft and a helper without going
//! through the control pipe. FilmCraft creates it (in `/dev/shm` when there is one, so it
//! stays in memory, else the temp folder) and both sides read and write it at the offsets the
//! messages name. Plain file I/O, no `unsafe`: the OS page cache makes it shared memory in
//! practice, and a helper is free to map it.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::protocol::ImageRef;

/// Large images are copied in this many parts at once: one thread moves a frame at a fraction of
/// what memory can do.
const LANES: usize = 4;

/// Images smaller than this (bytes) are copied by the calling thread.
const SPLIT_FROM: usize = 1 << 20;

/// An open frame exchange file.
pub struct Exchange {
    /// One handle per lane: Windows serialises the reads and writes of one handle.
    files: [File; LANES],
    path: PathBuf,
    /// Remove the file when dropped (the side that created it).
    owned: bool,
}

impl Exchange {
    /// Create a new, empty exchange file (FilmCraft's side).
    pub fn create() -> std::io::Result<Exchange> {
        static N: AtomicU64 = AtomicU64::new(0);
        let shm = Path::new("/dev/shm");
        let dir = if cfg!(target_os = "linux") && shm.is_dir() { shm.to_path_buf() } else { std::env::temp_dir() };
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        let path = dir.join(format!("filmcraft-helper-{}-{}-{nanos}.frames", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create_new(true);
        // Frames are the user's pixels and /dev/shm is shared: only this user may read them
        // (the helper runs as the same user).
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        // Kept in memory when there is room, rather than written to disk every frame.
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::attributes(&mut opts, FILE_ATTRIBUTE_TEMPORARY);
        let first = opts.open(&path)?;
        match lanes(first, &path) {
            Ok(files) => Ok(Exchange { files, path, owned: true }),
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                Err(e)
            }
        }
    }

    /// Open an exchange file FilmCraft created (the helper's side).
    pub fn open(path: &Path) -> std::io::Result<Exchange> {
        Ok(Exchange { files: lanes(reopen(path)?, path)?, path: path.to_path_buf(), owned: false })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Remove the file's name once both sides have it open (the open file stays usable), so
    /// nothing is left behind if either side dies. On Unix a helper can still reach a file without
    /// a name (`/proc/<pid>/fd`, a second link). On Windows it can't, so there the name stays until
    /// this side is dropped, unless the helper said it is `done` with it.
    pub fn unlink(&mut self, done: bool) {
        if (done || cfg!(unix)) && self.owned && std::fs::remove_file(&self.path).is_ok() {
            self.owned = false;
        }
    }

    /// Write `pixels` as the image `at` describes.
    pub fn write(&mut self, at: &ImageRef, pixels: &[[f32; 4]]) -> Result<(), String> {
        if at.pixels() != Some(pixels.len()) {
            return Err(format!("image is {}×{} but has {} pixels", at.width, at.height, pixels.len()));
        }
        let bytes: &[u8] = bytemuck::cast_slice(pixels);
        let len = part_len(bytes.len());
        in_lanes(&self.files, bytes.chunks(len), len, |file, part, at_part| write_all_at(file, part, at.offset + at_part)).map_err(io)
    }

    /// Read the image `at` describes into `out` (which must have its size).
    pub fn read_into(&mut self, at: &ImageRef, out: &mut [[f32; 4]]) -> Result<(), String> {
        if at.pixels() != Some(out.len()) {
            return Err(format!("image is {}×{} but the buffer has {} pixels", at.width, at.height, out.len()));
        }
        let bytes: &mut [u8] = bytemuck::cast_slice_mut(out);
        let len = part_len(bytes.len());
        in_lanes(&self.files, bytes.chunks_mut(len), len, |file, part, at_part| read_exact_at(file, part, at.offset + at_part)).map_err(io)
    }

    /// Read the image `at` describes.
    pub fn read(&mut self, at: &ImageRef) -> Result<Vec<[f32; 4]>, String> {
        let n = at.pixels().ok_or_else(|| format!("image {}×{} is too large", at.width, at.height))?;
        let mut out = vec![[0.0f32; 4]; n];
        self.read_into(at, &mut out)?;
        Ok(out)
    }
}

/// `FILE_ATTRIBUTE_TEMPORARY`.
#[cfg(windows)]
const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;

fn reopen(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).open(path)
}

fn lanes(first: File, path: &Path) -> std::io::Result<[File; LANES]> {
    Ok([first, reopen(path)?, reopen(path)?, reopen(path)?])
}

/// The size of the parts an image of `bytes` is copied in.
fn part_len(bytes: usize) -> usize {
    if bytes < SPLIT_FROM { bytes.max(1) } else { bytes.div_ceil(LANES) }
}

/// Run `copy` on every part with its offset, each part on its own handle and thread (the first on
/// this one). Every part has ended when this returns.
fn in_lanes<P: Send>(
    files: &[File; LANES],
    parts: impl Iterator<Item = P>,
    len: usize,
    copy: impl Fn(&File, P, u64) -> std::io::Result<()> + Sync,
) -> std::io::Result<()> {
    let copy = &copy;
    let mut work = files.iter().zip(parts).enumerate().map(|(i, (file, part))| move || copy(file, part, (i * len) as u64));
    let Some(mine) = work.next() else { return Ok(()) };
    std::thread::scope(|s| {
        let others: Vec<_> = work.map(|w| std::thread::Builder::new().spawn_scoped(s, w)).collect();
        let mut result = mine();
        for t in others {
            let r = match t {
                Ok(t) => t.join().unwrap_or_else(|_| Err(std::io::Error::other("a copy thread panicked"))),
                Err(e) => Err(e),
            };
            result = result.and(r);
        }
        result
    })
}

#[cfg(unix)]
fn write_all_at(file: &File, part: &[u8], at: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, part, at)
}

#[cfg(unix)]
fn read_exact_at(file: &File, part: &mut [u8], at: u64) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, part, at)
}

#[cfg(windows)]
fn write_all_at(file: &File, mut part: &[u8], mut at: u64) -> std::io::Result<()> {
    while !part.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_write(file, part, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        part = part.get(n..).unwrap_or_default();
        at += n as u64;
    }
    Ok(())
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut part: &mut [u8], mut at: u64) -> std::io::Result<()> {
    while !part.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_read(file, part, at)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        part = part.get_mut(n..).unwrap_or_default();
        at += n as u64;
    }
    Ok(())
}

fn io(e: std::io::Error) -> String {
    format!("frame exchange: {e}")
}

impl Drop for Exchange {
    fn drop(&mut self) {
        if self.owned {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_images_arrive_whole_and_a_short_file_is_an_error() {
        let mut a = Exchange::create().unwrap();
        let mut b = Exchange::open(a.path()).unwrap();
        let pixels: Vec<[f32; 4]> = (0..401 * 303).map(|i| [i as f32, 1.0, 2.0, -(i as f32)]).collect();
        let at = ImageRef { offset: 4096, width: 401, height: 303, origin: [0.0; 2], scale: 1.0 };
        a.write(&at, &pixels).unwrap();
        assert!(b.read(&at).unwrap() == pixels);
        assert!(b.read(&ImageRef { height: 304, ..at }).is_err());
    }

    #[test]
    fn both_sides_see_the_same_pixels() {
        let mut a = Exchange::create().unwrap();
        let mut b = Exchange::open(a.path()).unwrap();
        // Owner-only: frames are the user's pixels and /dev/shm is shared.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(a.path()).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let at = ImageRef { offset: 64, width: 2, height: 1, origin: [0.0; 2], scale: 1.0 };
        a.write(&at, &[[0.1, 0.2, 0.3, 0.4], [1.0, 2.0, 3.0, 4.0]]).unwrap();
        assert_eq!(b.read(&at).unwrap()[1], [1.0, 2.0, 3.0, 4.0]);
        assert!(b.write(&at, &[[0.0; 4]]).is_err(), "size mismatch is an error");
        // Gone from the folder at once, so nothing is left if either side is killed, but still usable.
        let p = a.path().to_path_buf();
        if cfg!(windows) {
            a.unlink(false);
            assert!(p.exists(), "a helper that didn't say it is done may still open it by name");
        }
        a.unlink(true);
        assert!(!p.exists());
        let far = ImageRef { offset: 1 << 20, ..at };
        b.write(&far, &[[5.0; 4], [6.0; 4]]).unwrap();
        assert_eq!(a.read(&far).unwrap(), [[5.0; 4], [6.0; 4]]);
    }
}

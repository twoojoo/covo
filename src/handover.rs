//! How the daemon gives way to its new version without closing anything: it writes down all
//! it knows and then runs the new program in its own process, which keeps the terminals
//! open and remains the parent of what runs in them.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{fs, thread};

use serde::Serialize;
use serde::de::DeserializeOwned;

/// What the new version answers when it can go on from what it was given. An older one
/// that knows nothing of this says something else.
pub const READY: &str = "ready to go on";
const CHECK_LIMIT: Duration = Duration::from_secs(10);

/// Raw data that would be wasteful in JSON.
#[derive(Default)]
pub struct Blobs(pub Vec<u8>);

/// Start and length.
pub type Place = (usize, usize);

impl Blobs {
    pub fn put(&mut self, bytes: &[u8]) -> Place {
        let start = self.0.len();
        self.0.extend_from_slice(bytes);
        (start, bytes.len())
    }

    pub fn get(&self, (start, length): Place) -> &[u8] {
        start.checked_add(length).and_then(|end| self.0.get(start..end)).unwrap_or_default()
    }
}

/// In memory only, as it has what is on the terminals.
pub fn write(state: &impl Serialize, blobs: &Blobs) -> io::Result<File> {
    let fd = unsafe { libc::memfd_create(c"covo".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    let state = serde_json::to_vec(state)?;
    file.write_all(&(state.len() as u64).to_le_bytes())?;
    file.write_all(&state)?;
    file.write_all(&blobs.0)?;
    Ok(file)
}

pub fn read<T: DeserializeOwned>(mut file: impl Read) -> io::Result<(T, Blobs)> {
    let mut length = [0; 8];
    file.read_exact(&mut length)?;
    let mut state = Vec::new();
    file.by_ref().take(u64::from_le_bytes(length)).read_to_end(&mut state)?;
    let mut blobs = Blobs::default();
    file.read_to_end(&mut blobs.0)?;
    Ok((serde_json::from_slice(&state)?, blobs))
}

/// The same memory from its beginning, for another reader.
pub fn reopen(fd: RawFd) -> io::Result<File> {
    File::open(format!("/proc/self/fd/{fd}"))
}

/// Where the program of this process is, even if it was replaced meanwhile.
pub fn program() -> io::Result<PathBuf> {
    let path = fs::read_link("/proc/self/exe")?;
    let bytes = path.as_os_str().as_bytes();
    let bytes = bytes.strip_suffix(b" (deleted)").unwrap_or(bytes);
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

/// Whether another version was installed in place of this one.
pub fn is_replaced() -> io::Result<bool> {
    let path = program()?;
    Ok(fs::read("/proc/self/exe")? != fs::read(path)?)
}

/// Ask the new program whether it can go on from here, before giving up anything.
pub fn check(program: &Path, state: &File) -> io::Result<()> {
    let mut child = Command::new(program)
        .arg("--check")
        .stdin(Stdio::from(reopen(state.as_raw_fd())?))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let start = Instant::now();
    while child.try_wait()?.is_none() {
        if start.elapsed() > CHECK_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("the new version does not answer"));
        }
        thread::sleep(Duration::from_millis(5));
    }
    let mut answer = String::new();
    if let Some(mut out) = child.stdout.take() {
        out.read_to_string(&mut answer)?;
    }
    if answer.trim() != READY {
        return Err(io::Error::other("the new version cannot go on from this one"));
    }
    Ok(())
}

/// Only returns if it fails.
pub fn replace(program: &Path, state: &File, files: &[RawFd]) -> io::Error {
    let text = |bytes: &[u8]| CString::new(bytes).map_err(io::Error::other);
    let number = state.as_raw_fd();
    let arguments = (|| {
        io::Result::Ok([
            text(program.as_os_str().as_bytes())?,
            text(b"--resume")?,
            text(number.to_string().as_bytes())?,
        ])
    })();
    let arguments = match arguments {
        Ok(arguments) => arguments,
        Err(error) => return error,
    };
    let pointers: Vec<_> = arguments.iter().map(|a| a.as_ptr()).chain([std::ptr::null()]).collect();
    let all = || files.iter().copied().chain([number]);
    all().for_each(|fd| keep(fd, true));
    unsafe { libc::execv(pointers[0], pointers.as_ptr()) };
    let error = io::Error::last_os_error();
    all().for_each(|fd| keep(fd, false));
    error
}

/// Whether a file stays open in the programs we run.
pub fn keep(fd: RawFd, on: bool) {
    unsafe { libc::fcntl(fd, libc::F_SETFD, if on { 0 } else { libc::FD_CLOEXEC }) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        let mut blobs = Blobs::default();
        let (a, b) = (blobs.put(b"one\xff"), blobs.put(b""));
        let file = write(&vec![a, b], &blobs).unwrap();
        for _ in 0..2 {
            let (places, read): (Vec<Place>, _) = read(reopen(file.as_raw_fd()).unwrap()).unwrap();
            assert_eq!(read.get(places[0]), b"one\xff");
            assert_eq!(read.get(places[1]), b"");
            assert_eq!(read.get((2, usize::MAX)), b"");
        }
    }

    #[test]
    fn others_are_refused() {
        let file = write(&0, &Blobs::default()).unwrap();
        // Ends well, but is not the new version of anything.
        assert!(check(Path::new("/bin/true"), &file).is_err());
        assert!(check(Path::new("/nowhere"), &file).is_err());
    }
}

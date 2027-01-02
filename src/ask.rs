//! Questions from the command line to the daemon, one per connection. They have a socket of
//! their own: on the other one the latest connection replaces the window.

use std::io::{self, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{fs, thread};

use serde::{Deserialize, Serialize};

use crate::proto::{self, FrameReader, State};

/// How long the daemon waits for a question, once connected.
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Debug, Serialize, Deserialize)]
pub enum Ask {
    /// Become the version that was installed, if another. `Already` once it is so.
    Update,
    State,
    /// These three are about saved commands.
    Start { command: u64 },
    Stop { command: u64 },
    Restart { command: u64 },
    /// What the running command has printed.
    Output { command: u64 },
    /// Run something in a new terminal.
    Run { folder: PathBuf, project: Option<u64>, command: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Answer {
    State(Box<State>),
    Done,
    /// There was nothing to do: it runs already, or it does not run.
    Already,
    Output { text: String },
    Problem { text: String },
}

pub fn socket_path() -> PathBuf {
    proto::runtime_dir().join("ask.sock")
}

/// Answer questions until the daemon ends. Each has its own thread, so that a slow one does
/// not hold the others.
pub fn serve(listener: UnixListener, answer: impl Fn(Ask) -> Option<Answer> + Clone + Send + 'static) {
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let answer = answer.clone();
            thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(PATIENCE));
                let mut frames = FrameReader::new(&stream);
                let Ok((_, payload)) = frames.read() else { return };
                let answer = match serde_json::from_slice(payload) {
                    Ok(ask) => answer(ask),
                    // From a newer version.
                    Err(_) => Some(Answer::Problem { text: OUTDATED.into() }),
                };
                if let Some(answer) = answer {
                    let _ = (&stream).write_all(&proto::json(&answer));
                }
            });
        }
    });
}

pub const OUTDATED: &str = "Covo was updated, but its background service is still the previous version.\n\
    Use Menu > Stop everything and quit, or \"covo quit\", then open Covo again.";

pub fn ask(stream: UnixStream, ask: &Ask) -> io::Result<Answer> {
    (&stream).write_all(&proto::json(ask))?;
    let mut frames = FrameReader::new(&stream);
    let (_, payload) = frames.read()?;
    Ok(serde_json::from_slice(payload)?)
}

/// The running daemon, if any.
pub fn find() -> Result<Option<UnixStream>, String> {
    match UnixStream::connect(socket_path()) {
        Ok(stream) => Ok(Some(stream)),
        // One from before this socket existed. Connecting to the other would close the window.
        Err(_) if is_running() => Err(OUTDATED.into()),
        Err(_) => Ok(None),
    }
}

/// The running daemon, or a new one.
pub fn find_or_start() -> Result<UnixStream, String> {
    if let Some(stream) = find()? {
        return Ok(stream);
    }
    connect(&socket_path()).map_err(|e| format!("Covo's background service does not start: {e}"))
}

/// End every terminal and the daemon, whatever its version. The window must be closed already.
pub fn shut_down() -> Result<(), String> {
    let error = |e: io::Error| format!("Covo's background service does not answer: {e}");
    let stream = UnixStream::connect(proto::socket_path()).map_err(error)?;
    (&stream).write_all(&proto::json(&proto::Request::Shutdown)).map_err(error)?;
    let start = Instant::now();
    while is_running() {
        if start.elapsed() > Duration::from_secs(10) {
            return Err("Covo's background service is still running".into());
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// The daemon holds a lock for as long as it lives.
pub fn is_running() -> bool {
    use std::os::fd::AsRawFd;
    let Ok(lock) = fs::File::open(proto::runtime_dir().join("daemon.lock")) else { return false };
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) != 0 }
}

/// Connect to one of the daemon's sockets, starting it if needed.
pub fn connect(path: &Path) -> io::Result<UnixStream> {
    if let Ok(stream) = UnixStream::connect(path) {
        return Ok(stream);
    }
    start_daemon()?;
    let start = Instant::now();
    loop {
        match UnixStream::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(error) if start.elapsed() > Duration::from_secs(5) => return Err(error),
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// As a service when installed, so that it does not belong to the window's own group
/// of processes. Otherwise directly, from next to this program.
fn start_daemon() -> io::Result<()> {
    let service = Command::new("systemctl")
        .args(["--user", "start", "covo.service"])
        .stderr(Stdio::null())
        .status();
    if service.is_ok_and(|s| s.success()) {
        return Ok(());
    }
    let mut daemon = Command::new(std::env::current_exe()?.with_file_name("covod"));
    // Nothing of ours: a script would wait for it to be closed.
    daemon.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    unsafe {
        daemon.pre_exec(|| if libc::setsid() < 0 { Err(io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut child = daemon.spawn()?;
    thread::spawn(move || child.wait());
    Ok(())
}

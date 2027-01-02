//! Keeps terminals running whether or not the window is open.

use std::fs::File;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::{fs, io};

use covo_core::saved::{Saved, data_dir};
use covo_core::daemon::Sockets;
use covo_core::{ask, daemon, handover, proto, session};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let result = match args.next().as_deref() {
        Some("--version") => {
            println!("covod {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        // These two are for the previous version, when this one takes its place.
        Some("--check") => {
            if daemon::check(io::stdin()) {
                println!("{}", handover::READY);
            }
            Ok(())
        }
        Some("--resume") => resume(args.next().and_then(|fd| fd.parse().ok())),
        Some(other) => Err(io::Error::other(format!("unknown option {other}"))),
        None => start(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("covod: {error}");
            ExitCode::FAILURE
        }
    }
}

fn start() -> io::Result<()> {
    let dir = session::make_runtime_dir()?;
    // Held until the process ends, however it does.
    let lock = File::create(dir.join("daemon.lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        eprintln!("covod: already running");
        return Ok(());
    }
    // Left by one that did not end well: nobody else has the lock.
    remove_sockets();
    let listener = UnixListener::bind(proto::socket_path())?;
    let questions = UnixListener::bind(ask::socket_path())?;
    let login = first_since_login(&dir);
    let sockets = Sockets { listener, questions, lock };
    let result = daemon::run(sockets, Saved::default_path(), data_dir(), login);
    remove_sockets();
    result
}

/// This process was the previous version until a moment ago.
fn resume(state: Option<RawFd>) -> io::Result<()> {
    let state = state.ok_or(io::ErrorKind::InvalidInput)?;
    let state = handover::reopen(state).map(|file| {
        unsafe { libc::close(state) };
        file
    })?;
    let result = daemon::resume(state, Saved::default_path(), data_dir());
    remove_sockets();
    result
}

fn remove_sockets() {
    for path in [proto::socket_path(), ask::socket_path()] {
        let _ = fs::remove_file(path);
    }
}

/// Whether no other daemon ran since the user logged in. The folder alone cannot tell,
/// as it outlives a quick logout, so it holds systemd's id of the desktop session.
fn first_since_login(dir: &Path) -> bool {
    let output = Command::new("systemctl")
        .args(["--user", "show", "graphical-session.target", "--property=InvocationID", "--value"])
        .output();
    let session = output.map(|o| o.stdout.trim_ascii().to_vec()).unwrap_or_default();
    let file = dir.join("login");
    if session.is_empty() || fs::read(&file).is_ok_and(|last| last == session) {
        return false;
    }
    // Unable to remember it, commands would start again each time.
    fs::write(&file, session).is_ok()
}

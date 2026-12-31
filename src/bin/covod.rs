//! Keeps terminals running whether or not the window is open.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::{fs, io};

use covo_core::saved::{Saved, data_dir};
use covo_core::{ask, daemon, proto, session};

fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--version") {
        println!("covod {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match start() {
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
    let path = proto::socket_path();
    // Left by one that did not end well: nobody else has the lock.
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    let asks = ask::socket_path();
    let _ = fs::remove_file(&asks);
    let questions = UnixListener::bind(&asks)?;
    let login = first_since_login(&dir);
    daemon::run(listener, questions, Saved::default_path(), data_dir(), login);
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(&asks);
    Ok(())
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

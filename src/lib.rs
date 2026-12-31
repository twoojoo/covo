//! What the daemon (covod) and the window (covo) share. No GTK here.

pub mod asking;
pub mod colors;
pub mod cron;
pub mod daemon;
pub mod diary;
pub mod dump;
pub mod proto;
pub mod saved;
pub mod schedule;
pub mod session;

/// Also the name of the desktop file and of the icon.
pub const APP_ID: &str = "io.github.twoojoo.Covo";

/// Answers `--version`, without a desktop. The installer relies on it to tell whether
/// this build works on the system.
pub fn print_version(program: &str) -> bool {
    let asked = std::env::args_os().skip(1).any(|arg| arg == "--version");
    if asked {
        println!("{program} {}", env!("CARGO_PKG_VERSION"));
    }
    asked
}

//! What the daemon (covod) and the window (covo) share. No GTK here.

pub mod ask;
pub mod asking;
pub mod cli;
pub mod colors;
pub mod cron;
pub mod daemon;
pub mod diary;
pub mod dump;
pub mod find;
pub mod handover;
pub mod ports;
pub mod proto;
pub mod reopen;
pub mod saved;
pub mod schedule;
pub mod session;
pub mod status;

/// Also the name of the desktop file and of the icon.
pub const APP_ID: &str = "io.github.twoojoo.Covo";

//! Bring the window forward, even from another workspace.
//!
//! GNOME only lets an app do so with proof that the user asked for it, but its custom
//! shortcuts start commands without any: the window would just be marked as wanting
//! attention. So announce the launch ourselves, as GTK does for the apps it starts. GTK has
//! no function for that, hence this very small Wayland client.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use adw::prelude::*;

pub fn summon(window: &adw::ApplicationWindow) {
    let wayland = WidgetExt::display(window).type_().name() == "GdkWaylandDisplay";
    if wayland && window.is_mapped() {
        match announce_launch() {
            Ok(id) => window.set_startup_id(&id),
            Err(error) => eprintln!("cannot announce the launch: {error}"),
        }
    }
    window.present();
}

// Objects, numbered in the order they are created, as the protocol requires.
const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const FIRST_SYNC: u32 = 3;
const SHELL: u32 = 4;
const SECOND_SYNC: u32 = 5;

/// Tell the compositor that an app is starting. Returns the id that activates its window.
fn announce_launch() -> io::Result<String> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let id = format!("covo-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));

    let name = std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
    let dir = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default();
    let mut stream = UnixStream::connect(PathBuf::from(dir).join(name))?;
    // The window waits for this.
    stream.set_read_timeout(Some(Duration::from_millis(500)))?;

    // wl_display.get_registry, wl_display.sync
    send(&mut stream, DISPLAY, 1, &[&number(REGISTRY)])?;
    send(&mut stream, DISPLAY, 0, &[&number(FIRST_SYNC)])?;
    let mut shell = None;
    loop {
        match receive(&mut stream)? {
            (REGISTRY, 0, body) => {
                let (global, interface, version) = parse_global(&body).ok_or_else(invalid)?;
                // The request below exists since version 3.
                if interface == b"gtk_shell1" && version >= 3 {
                    shell = Some(global);
                }
            }
            (FIRST_SYNC, ..) => break,
            _ => (),
        }
    }
    let shell = shell.ok_or_else(|| io::Error::other("no gtk_shell1"))?;

    // wl_registry.bind, gtk_shell1.notify_launch
    let interface = string("gtk_shell1");
    send(&mut stream, REGISTRY, 0, &[&number(shell), &interface, &number(3), &number(SHELL)])?;
    send(&mut stream, SHELL, 3, &[&string(&id)])?;
    send(&mut stream, DISPLAY, 0, &[&number(SECOND_SYNC)])?;
    while receive(&mut stream)?.0 != SECOND_SYNC {}
    Ok(id)
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn number(n: u32) -> [u8; 4] {
    n.to_ne_bytes()
}

/// Length with the final zero, the text, then padding to four bytes.
fn string(text: &str) -> Vec<u8> {
    let mut bytes = number(text.len() as u32 + 1).to_vec();
    bytes.extend(text.as_bytes());
    bytes.push(0);
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes
}

fn send(stream: &mut UnixStream, object: u32, request: u32, args: &[&[u8]]) -> io::Result<()> {
    let body = args.concat();
    let size = body.len() as u32 + 8;
    stream.write_all(&[&number(object)[..], &number(size << 16 | request), &body].concat())
}

/// Object, event and arguments. Errors from the compositor become ours.
fn receive(stream: &mut UnixStream) -> io::Result<(u32, u32, Vec<u8>)> {
    let mut head = [0; 8];
    stream.read_exact(&mut head)?;
    let word = |at: usize| u32::from_ne_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    let (object, size, event) = (word(0), word(4) >> 16, word(4) & 0xffff);
    let mut body = vec![0; (size as usize).checked_sub(8).ok_or_else(invalid)?];
    stream.read_exact(&mut body)?;
    if (object, event) == (DISPLAY, 0) {
        return Err(io::Error::other(String::from_utf8_lossy(&body).into_owned()));
    }
    Ok((object, event, body))
}

/// Number, interface and version of something the compositor offers.
fn parse_global(body: &[u8]) -> Option<(u32, &[u8], u32)> {
    let word = |at: usize| Some(u32::from_ne_bytes(body.get(at..at + 4)?.try_into().ok()?));
    let length = word(4)? as usize;
    let interface = body.get(8..8 + length.checked_sub(1)?)?;
    Some((word(0)?, interface, word(8 + length.next_multiple_of(4))?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globals() {
        for name in ["wl_shm", "gtk_shell1", "abc", "abcd"] {
            let body = [&number(28)[..], &string(name), &number(5)].concat();
            assert_eq!(parse_global(&body), Some((28, name.as_bytes(), 5)));
        }
        assert_eq!(parse_global(&[0; 6]), None);
        assert_eq!(parse_global(&[255; 16]), None);
    }
}

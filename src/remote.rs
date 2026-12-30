//! The window's side of the connection to the daemon.

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;
use covo_core::proto::{
    self, FrameReader, INPUT, JSON, OUTPUT, Reply, Request, SCREEN, Size, take_id, take_u16,
};

pub enum News {
    Reply(Reply),
    /// This terminal has something new to draw.
    Changed(u64),
    Clipboard(String),
    /// The daemon is gone.
    Lost,
}

type Sender = async_channel::Sender<News>;

/// The daemon answers programs' questions: here only the clipboard matters.
#[derive(Clone)]
pub struct Proxy(Sender);

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        if let Event::ClipboardStore(_, text) = event {
            let _ = self.0.try_send(News::Clipboard(text));
        }
    }
}

/// A copy of one of the daemon's terminals, to draw it and select text.
pub struct Remote {
    id: u64,
    pub term: FairMutex<Term<Proxy>>,
    parser: Mutex<Processor>,
    dirty: AtomicBool,
    news: Sender,
    out: Arc<Mutex<UnixStream>>,
}

impl Remote {
    fn new(id: u64, news: Sender, out: Arc<Mutex<UnixStream>>) -> Self {
        Self {
            id,
            term: FairMutex::new(new_term(Size { cols: 80, lines: 24 }, &news)),
            parser: Mutex::default(),
            dirty: AtomicBool::new(false),
            news,
            out,
        }
    }

    pub fn write(&self, bytes: &[u8]) {
        if !bytes.is_empty() {
            send(&self.out, &proto::frame(INPUT, &[&self.id.to_le_bytes(), bytes]));
        }
    }

    pub fn resize(&self, cols: u16, lines: u16, width: u16, height: u16) {
        let request = Request::Resize { id: self.id, cols, lines, width, height };
        send(&self.out, &proto::json(&request));
    }

    /// Call before drawing, so that later output asks for a new redraw.
    pub fn clear_dirty(&self) {
        self.dirty.store(false, Ordering::Release);
    }

    /// Merges bursts into one redraw.
    fn changed(&self) {
        if !self.dirty.swap(true, Ordering::AcqRel) {
            let _ = self.news.try_send(News::Changed(self.id));
        }
    }

    fn show(&self, bytes: &[u8]) {
        self.parser.lock().unwrap().advance(&mut *self.term.lock(), bytes);
        self.changed();
    }

    fn start_over(&self, size: Size, contents: &[u8]) {
        let mut parser = self.parser.lock().unwrap();
        *parser = Processor::new();
        let mut term = new_term(size, &self.news);
        parser.advance(&mut term, contents);
        *self.term.lock() = term;
        drop(parser);
        self.changed();
    }

    fn sync_deadline(&self) -> Option<Instant> {
        self.parser.lock().unwrap().sync_timeout().sync_timeout()
    }

    /// Show output held back by a synchronized update that never ended.
    fn end_sync(&self) {
        self.parser.lock().unwrap().stop_sync(&mut *self.term.lock());
        self.changed();
    }
}

fn new_term(size: Size, news: &Sender) -> Term<Proxy> {
    Term::new(Config::default(), &size, Proxy(news.clone()))
}

fn send(out: &Mutex<UnixStream>, frame: &[u8]) {
    // If the daemon is gone, the reading side tells.
    let _ = out.lock().unwrap().write_all(frame);
}

type Remotes = Arc<Mutex<HashMap<u64, Arc<Remote>>>>;

pub struct Link {
    out: Arc<Mutex<UnixStream>>,
    remotes: Remotes,
    news: Sender,
}

impl Link {
    /// Connect to the daemon, starting it if needed.
    pub fn open() -> io::Result<(Self, async_channel::Receiver<News>)> {
        let stream = connect()?;
        let out = Arc::new(Mutex::new(stream.try_clone()?));
        let remotes = Remotes::default();
        let (news, receiver) = async_channel::unbounded();
        thread::spawn({
            let (remotes, news, out) = (remotes.clone(), news.clone(), out.clone());
            move || {
                let _ = listen(stream, &remotes, &news, &out);
                let _ = news.try_send(News::Lost);
            }
        });
        Ok((Self { out, remotes, news }, receiver))
    }

    pub fn request(&self, request: &Request) {
        send(&self.out, &proto::json(request));
    }

    pub fn terminal(&self, id: u64) -> Arc<Remote> {
        terminal(&self.remotes, id, &self.news, &self.out)
    }

    pub fn forget(&self, id: u64) {
        self.remotes.lock().unwrap().remove(&id);
    }
}

fn terminal(
    remotes: &Remotes,
    id: u64,
    news: &Sender,
    out: &Arc<Mutex<UnixStream>>,
) -> Arc<Remote> {
    let mut remotes = remotes.lock().unwrap();
    let new = || Arc::new(Remote::new(id, news.clone(), out.clone()));
    remotes.entry(id).or_insert_with(new).clone()
}

fn listen(
    stream: UnixStream,
    remotes: &Remotes,
    news: &Sender,
    out: &Arc<Mutex<UnixStream>>,
) -> io::Result<()> {
    let mut frames = FrameReader::new(stream);
    // The terminal in the middle of a synchronized update.
    let mut syncing: Option<(Arc<Remote>, Instant)> = None;
    loop {
        if let Some((remote, deadline)) = &syncing {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                remote.end_sync();
                syncing = None;
                continue;
            }
            frames.stream().set_read_timeout(Some(left))?;
        }
        let waited = syncing.is_some();
        let (kind, payload) = match frames.read() {
            Ok(frame) => frame,
            Err(error) if waited && error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(error),
        };
        match kind {
            OUTPUT | SCREEN => {
                let Some((id, rest)) = take_id(payload) else { continue };
                let remote = terminal(remotes, id, news, out);
                if kind == OUTPUT {
                    remote.show(rest);
                } else if let Some((cols, rest)) = take_u16(rest)
                    && let Some((lines, rest)) = take_u16(rest)
                {
                    remote.start_over(Size { cols: cols.into(), lines: lines.into() }, rest);
                }
                let same = syncing.as_ref().is_some_and(|(r, _)| r.id == id);
                match remote.sync_deadline() {
                    Some(deadline) if same || syncing.is_none() => {
                        syncing = Some((remote, deadline));
                    }
                    // One at a time is enough: they last moments.
                    Some(_) => remote.end_sync(),
                    None if same => syncing = None,
                    None => (),
                }
            }
            // Skipped if from a newer daemon with something we do not know.
            JSON => match serde_json::from_slice(payload) {
                Ok(Reply::Resized { id, cols, lines }) => {
                    let remote = terminal(remotes, id, news, out);
                    remote.term.lock().resize(Size { cols: cols.into(), lines: lines.into() });
                    remote.changed();
                }
                Ok(reply) => {
                    let _ = news.try_send(News::Reply(reply));
                }
                Err(error) => eprintln!("unknown message: {error}"),
            },
            _ => (),
        }
        if waited && syncing.is_none() {
            frames.stream().set_read_timeout(None)?;
        }
    }
}

fn connect() -> io::Result<UnixStream> {
    let path = proto::socket_path();
    if let Ok(stream) = UnixStream::connect(&path) {
        return Ok(stream);
    }
    start_daemon()?;
    let start = Instant::now();
    loop {
        match UnixStream::connect(&path) {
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
    daemon.stdin(Stdio::null()).stdout(Stdio::null());
    unsafe {
        daemon.pre_exec(|| if libc::setsid() < 0 { Err(io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut child = daemon.spawn()?;
    thread::spawn(move || child.wait());
    Ok(())
}

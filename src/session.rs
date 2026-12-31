//! One process in a pseudoterminal, with its screen kept up to date by Alacritty's
//! engine whether or not a window is watching.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use std::{ptr, thread};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;

use crate::asking::{self, Quiet};
use crate::diary::Capture;
use crate::dump::{BELL, RESET, Unfinished, dump};
use crate::proto::{self, OUTPUT, Reply, SCREEN, Size};
use crate::status::{self, Heard, decode_base64};

const BASH_HOOK: &str = include_str!("../data/hook.bash");
const ZSH_HOOK: &str = include_str!("../data/hook.zsh");
const FISH_HOOK: &str = include_str!("../data/hook.fish");
/// Output waiting for the window before terminals slow down.
const QUEUE_LIMIT: usize = 4 << 20;
/// How long a stuck window may hold a terminal back.
const PATIENCE: Duration = Duration::from_secs(1);
/// How long to look for output after the process ended, if others still write.
const DRAIN: Duration = Duration::from_millis(500);

pub enum Note {
    Engine(Event),
    /// The shell hook.
    Shell(Report),
    /// The program says how it is doing.
    Status(status::Report),
    /// Some shell, perhaps remote, is back at its prompt.
    Prompt,
    Reset,
    /// The program wants the user, perhaps saying why.
    Attention(Option<String>),
    Exited(i32),
}

/// Passes on what the engine wants done outside the terminal.
#[derive(Clone)]
pub struct Proxy(Arc<dyn Fn(Note) + Send + Sync>);

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        // Titles and bells are found by `show_output`.
        if matches!(
            event,
            Event::PtyWrite(_) | Event::ColorRequest(..) | Event::TextAreaSizeRequest(_)
        ) {
            (self.0)(Note::Engine(event));
        }
    }
}

/// What a connected window is waiting to receive.
pub struct Client {
    pub number: u64,
    queue: Mutex<Queue>,
    changed: Condvar,
    stream: UnixStream,
}

#[derive(Default)]
struct Queue {
    frames: VecDeque<Vec<u8>>,
    bytes: usize,
    closed: bool,
    /// Some terminal skipped output: its screen must be sent again.
    lagging: bool,
}

impl Client {
    /// `caught_up` is called when everything was sent after skipping something.
    pub fn new(
        number: u64,
        stream: UnixStream,
        caught_up: impl Fn() + Send + 'static,
    ) -> io::Result<Arc<Self>> {
        let mut out = stream.try_clone()?;
        let client = Arc::new(Self {
            number,
            queue: Mutex::default(),
            changed: Condvar::new(),
            stream,
        });
        let this = client.clone();
        thread::spawn(move || {
            loop {
                let mut queue = this.queue.lock().unwrap();
                while queue.frames.is_empty() && !queue.closed {
                    if queue.lagging {
                        queue.lagging = false;
                        caught_up();
                    }
                    queue = this.changed.wait(queue).unwrap();
                }
                let Some(frame) = queue.frames.pop_front() else { break };
                drop(queue);
                let sent = out.write_all(&frame);
                this.queue.lock().unwrap().bytes -= frame.len();
                this.changed.notify_all();
                if sent.is_err() {
                    break;
                }
            }
            this.close();
        });
        Ok(client)
    }

    pub fn push(&self, frame: Vec<u8>) {
        let mut queue = self.queue.lock().unwrap();
        if !queue.closed {
            queue.bytes += frame.len();
            queue.frames.push_back(frame);
            self.changed.notify_all();
        }
    }

    /// Wait until there is room for more output; false if it takes too long.
    fn wait_room(&self) -> bool {
        let queue = self.queue.lock().unwrap();
        let full = |q: &mut Queue| q.bytes > QUEUE_LIMIT && !q.closed;
        let (_queue, wait) = self.changed.wait_timeout_while(queue, PATIENCE, full).unwrap();
        !wait.timed_out()
    }

    fn set_lagging(&self) {
        self.queue.lock().unwrap().lagging = true;
        self.changed.notify_all();
    }

    pub fn close(&self) {
        let mut queue = self.queue.lock().unwrap();
        queue.closed = true;
        queue.frames.clear();
        self.changed.notify_all();
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    fn is_closed(&self) -> bool {
        self.queue.lock().unwrap().closed
    }
}

pub struct Screen {
    pub term: Term<Proxy>,
    parser: Processor,
    unfinished: Unfinished,
    watcher: Option<Arc<Client>>,
    /// The watcher missed some output.
    stale: bool,
    /// Bytes of output so far.
    received: u64,
    /// Output of the running command, for the diary.
    capture: Option<Capture>,
    /// Of those that ended and that the daemon has not asked for yet.
    captured: VecDeque<Capture>,
}

/// What the shell hook tells us.
#[derive(Debug, PartialEq)]
pub enum Report {
    /// A command started. The text is missing when the user hid it from history.
    Start(Option<String>),
    End(i32),
}

/// Whether the shell reports commands by itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hook {
    /// It never will: we only know whether something is running.
    None,
    /// Loaded at this time, but the shell is still starting. The user's files may even
    /// have left it out.
    Expected(Instant),
    Working,
}

pub struct Session {
    /// Terminal id, as the window knows it.
    tab: u64,
    pub shell_pid: i32,
    pub hook: Hook,
    /// Runs one command: there is no prompt to protect from signals.
    one_shot: bool,
    screen: Arc<Mutex<Screen>>,
    master: Arc<OwnedFd>,
    input: Sender<Vec<u8>>,
    signal: UnixStream,
    closed: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
}

impl Session {
    /// Start an interactive shell, or one that runs a single command and ends.
    pub fn spawn(
        shell: &Path,
        tab: u64,
        folder: &Path,
        command: Option<&str>,
        size: Size,
        notify: impl Fn(Note) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let token = random_token()?;
        let (master, slave) = open_pty(size)?;

        let mut builder = Command::new(shell);
        if let Some(command) = command {
            // Interactive, so that aliases and PATH are the usual ones.
            builder.args(["-i", "-c", command]);
        }
        let hooked = command.is_none() && add_hook(&mut builder, shell, &token)?;
        builder
            .current_dir(folder)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env("TERM_PROGRAM", "covo")
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        // About the daemon, not about the programs it runs.
        for name in [
            "INVOCATION_ID",
            "JOURNAL_STREAM",
            "MANAGERPID",
            "MANAGERPIDFDID",
            "SYSTEMD_EXEC_PID",
            "NOTIFY_SOCKET",
            "MEMORY_PRESSURE_WATCH",
            "MEMORY_PRESSURE_WRITE",
            "XDG_ACTIVATION_TOKEN",
            "DESKTOP_STARTUP_ID",
        ] {
            builder.env_remove(name);
        }
        unsafe {
            builder.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                for signal in [libc::SIGCHLD, libc::SIGHUP, libc::SIGINT, libc::SIGQUIT] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        let mut child = builder.spawn()?;
        // It holds the terminal's other end, which must close with the process.
        drop(builder);
        let shell_pid = child.id() as i32;

        let notify: Arc<dyn Fn(Note) + Send + Sync> = Arc::new(notify);
        let screen = Arc::new(Mutex::new(Screen {
            term: Term::new(Config::default(), &size, Proxy(notify.clone())),
            parser: Processor::new(),
            unfinished: Unfinished::default(),
            watcher: None,
            stale: false,
            received: 0,
            capture: command.is_some().then(Capture::default),
            captured: VecDeque::new(),
        }));
        let master = Arc::new(master);
        let closed = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(AtomicBool::new(false));
        let (signal, wake) = UnixStream::pair()?;

        let status = Arc::new(AtomicI32::new(0));
        thread::spawn({
            let (status, ended, mut signal) = (status.clone(), ended.clone(), signal.try_clone()?);
            move || {
                let code = child.wait().ok().and_then(|s| s.code().or(s.signal().map(|n| 128 + n)));
                status.store(code.unwrap_or(0), Ordering::Release);
                ended.store(true, Ordering::Release);
                let _ = signal.write_all(b"x");
            }
        });
        thread::spawn({
            let (master, screen, closed) = (master.clone(), screen.clone(), closed.clone());
            move || {
                read_output(tab, &master, wake, &screen, &closed, &token, &*notify);
                drop(master);
                if !closed.load(Ordering::Acquire) {
                    notify(Note::Exited(status.load(Ordering::Acquire)));
                }
            }
        });
        let (input, typed) = mpsc::channel::<Vec<u8>>();
        thread::spawn({
            let (master, closed) = (master.clone(), closed.clone());
            move || {
                for bytes in typed {
                    write_input(&master, &bytes, &closed);
                }
            }
        });

        Ok(Self {
            tab,
            shell_pid,
            hook: if hooked { Hook::Expected(Instant::now()) } else { Hook::None },
            one_shot: command.is_some(),
            screen,
            master,
            input,
            signal,
            closed,
            ended,
        })
    }

    pub fn screen(&self) -> MutexGuard<'_, Screen> {
        self.screen.lock().unwrap()
    }

    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.input.send(bytes.into());
    }

    /// Send the whole screen, then all that follows.
    pub fn watch(&self, client: &Arc<Client>) {
        let mut screen = self.screen();
        let same = screen.watcher.as_ref().is_some_and(|w| w.number == client.number);
        if same && !screen.stale {
            return;
        }
        let Screen { term, parser, .. } = &mut *screen;
        // Output held back for a synchronized update is not on the screen yet.
        if parser.sync_bytes_count() > 0 {
            parser.stop_sync(term);
        }
        let (cols, lines) = (term.columns() as u16, term.screen_lines() as u16);
        let contents = dump(term);
        client.push(proto::frame(
            SCREEN,
            &[
                &self.tab.to_le_bytes(),
                &cols.to_le_bytes(),
                &lines.to_le_bytes(),
                &contents,
                screen.unfinished.bytes(),
            ],
        ));
        screen.watcher = Some(client.clone());
        screen.stale = false;
    }

    /// Whether the window missed some output and needs the whole screen again.
    pub fn is_stale(&self) -> bool {
        self.screen().stale
    }

    pub fn is_watched_by(&self, client: &Client) -> bool {
        self.screen().watcher.as_ref().is_some_and(|w| w.number == client.number)
    }

    /// Whoever watches must resize at the same point of the output, or lines would
    /// wrap differently.
    pub fn resize(&self, size: Size, width: u16, height: u16) {
        let mut screen = self.screen();
        if screen.term.columns() == size.cols && screen.term.screen_lines() == size.lines {
            return;
        }
        screen.term.resize(size);
        let (cols, lines) = (size.cols as u16, size.lines as u16);
        if let Some(client) = &screen.watcher {
            client.push(proto::json(&Reply::Resized { id: self.tab, cols, lines }));
        }
        let size = libc::winsize {
            ws_row: lines,
            ws_col: cols,
            ws_xpixel: cols.saturating_mul(width),
            ws_ypixel: lines.saturating_mul(height),
        };
        unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &size) };
    }

    /// Process group in the foreground, if it is not the shell itself.
    pub fn foreground(&self) -> Option<i32> {
        // The process is gone: its number may already belong to another one.
        if self.ended.load(Ordering::Acquire) {
            return None;
        }
        let pgrp = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        // A shell may turn into its only command, keeping the same process.
        (pgrp > 0 && (self.one_shot || pgrp != self.shell_pid)).then_some(pgrp)
    }

    /// Output of the command that ended, or of the one still running. To be asked once for
    /// each command, in order.
    pub fn take_output(&self) -> Option<Capture> {
        let mut screen = self.screen();
        screen.captured.pop_front().or_else(|| screen.capture.take())
    }

    /// Changes whenever something is printed.
    pub fn received(&self) -> u64 {
        self.screen().received
    }

    /// What the running program asks, if it stopped to wait for an answer. Only makes sense
    /// once it is quiet.
    pub fn question(&self) -> Option<String> {
        if self.ended.load(Ordering::Acquire) {
            return None;
        }
        let master = self.master.as_raw_fd();
        let mut mode: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(master, &mut mode) } != 0 {
            return None;
        }
        let (line, full_screen) = {
            let term = &self.screen().term;
            let cursor = term.grid().cursor.point;
            let line = match cursor.column.0 {
                0 => String::new(),
                column => {
                    let start = Point::new(cursor.line, Column(0));
                    term.bounds_to_string(start, Point::new(cursor.line, Column(column - 1)))
                }
            };
            (line, term.mode().contains(TermMode::ALT_SCREEN))
        };
        if full_screen || line.trim().is_empty() {
            return None;
        }
        // Even the shell itself: it may be running "read".
        let group = unsafe { libc::tcgetpgrp(master) };
        asking::question(Quiet {
            line: &line,
            full_screen,
            by_line: mode.c_lflag & libc::ICANON != 0,
            echo: mode.c_lflag & libc::ECHO != 0,
            reading: group > 0 && asking::is_reading(group),
        })
    }

    /// Signal the running command; the shell survives.
    pub fn signal(&self, signal: i32) {
        match self.foreground() {
            Some(pgrp) => unsafe {
                libc::kill(-pgrp, signal);
            },
            // A shell loop or builtin: only Ctrl+C can reach it.
            None => self.write(*b"\x03"),
        }
    }

    pub fn cwd(&self) -> Option<PathBuf> {
        if self.ended.load(Ordering::Acquire) {
            return None;
        }
        fs::read_link(format!("/proc/{}/cwd", self.shell_pid)).ok()
    }

    /// Last lines of output, for messages about how a command ended. Leaves out the
    /// "exit" that an interactive bash prints by itself.
    pub fn tail(&self, count: usize) -> String {
        let term = &self.screen().term;
        let end = Point::new(term.bottommost_line(), term.last_column());
        let first = term.topmost_line().max(Line(end.line.0 - 100));
        let text = term.bounds_to_string(Point::new(first, Column(0)), end);
        let lines: Vec<_> =
            text.lines().map(str::trim_end).filter(|l| !l.is_empty() && *l != "exit").collect();
        lines[lines.len().saturating_sub(count)..].join("\n")
    }

    /// All that is left of the output, for reading.
    pub fn text(&self) -> String {
        let term = &self.screen().term;
        let start = Point::new(term.topmost_line(), Column(0));
        let end = Point::new(term.bottommost_line(), term.last_column());
        let text = term.bounds_to_string(start, end);
        let lines: Vec<_> = text.lines().map(str::trim_end).collect();
        let text = lines.join("\n").trim_end().to_owned();
        // Printed by an interactive bash as it ends.
        let ended = self.one_shot && self.ended.load(Ordering::Acquire);
        match text.strip_suffix("exit") {
            Some(rest) if ended && (rest.is_empty() || rest.ends_with('\n')) => {
                rest.trim_end().to_owned()
            }
            _ => text,
        }
    }

    /// Hang up: the shell and its command are told to end.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(pgrp) = self.foreground() {
            unsafe { libc::kill(-pgrp, libc::SIGHUP) };
        }
        if !self.ended.load(Ordering::Acquire) {
            unsafe { libc::kill(self.shell_pid, libc::SIGHUP) };
        }
        let _ = (&self.signal).write_all(b"c");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

fn poll(fds: &mut [libc::pollfd], timeout: Option<Duration>) -> i32 {
    // Rounded up, not to spin during the last millisecond.
    let timeout = timeout.map_or(-1, |t| t.as_millis() as i32 + 1);
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) }
}

fn watch_fd(fd: RawFd, events: i16) -> libc::pollfd {
    libc::pollfd { fd, events, revents: 0 }
}

/// Runs until the process ended and its output was read, or the session was closed.
fn read_output(
    tab: u64,
    master: &OwnedFd,
    mut wake: UnixStream,
    screen: &Mutex<Screen>,
    closed: &AtomicBool,
    token: &str,
    notify: &dyn Fn(Note),
) {
    let mut buffer = vec![0; 65536];
    let mut fds =
        [watch_fd(master.as_raw_fd(), libc::POLLIN), watch_fd(wake.as_raw_fd(), libc::POLLIN)];
    // Set when the process has ended.
    let mut deadline: Option<Instant> = None;
    loop {
        let sync = screen.lock().unwrap().parser.sync_timeout().sync_timeout();
        let timeout = match deadline {
            Some(_) => Some(Duration::ZERO),
            None => sync.map(|at| at.saturating_duration_since(Instant::now())),
        };
        let ready = poll(&mut fds, timeout);
        if closed.load(Ordering::Acquire) {
            return;
        }
        if deadline.is_some_and(|at| ready == 0 || Instant::now() > at) {
            return;
        }
        if sync.is_some_and(|at| Instant::now() >= at) {
            let Screen { term, parser, .. } = &mut *screen.lock().unwrap();
            parser.stop_sync(term);
        }
        if fds[1].revents != 0 {
            let _ = wake.read(&mut [0; 8]);
            fds[1].fd = -1;
            deadline = Some(Instant::now() + DRAIN);
        }
        if fds[0].revents == 0 {
            continue;
        }

        // Gather what is there, to handle it in one go.
        let mut length = 0;
        while length < buffer.len() {
            match read_fd(master, &mut buffer[length..]) {
                Ok(0) => break,
                Ok(n) => length += n,
                Err(error) => {
                    if !matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
                    {
                        // Nobody has the other end any more: wait for the exit status.
                        fds[0].fd = -1;
                        fds[0].revents = 0;
                    }
                    break;
                }
            }
        }
        if length > 0 {
            show_output(tab, screen, &buffer[..length], token, notify);
        }
    }
}

fn show_output(
    tab: u64,
    screen: &Mutex<Screen>,
    bytes: &[u8],
    token: &str,
    notify: &dyn Fn(Note),
) {
    // Wait before taking the lock, which others need meanwhile.
    let watcher = {
        let mut screen = screen.lock().unwrap();
        if screen.watcher.as_ref().is_some_and(|w| w.is_closed()) {
            screen.watcher = None;
        }
        screen.watcher.clone().filter(|_| !screen.stale)
    };
    let room = watcher.is_none_or(|w| w.wait_room());

    let mut screen = screen.lock().unwrap();
    let Screen { term, parser, unfinished, watcher, stale, received, capture, captured } =
        &mut *screen;
    *received += bytes.len() as u64;
    let mut from = 0;
    // Before the engine, which answers questions: programs ask about OSC 7501 and then
    // something every terminal answers, and give up if that answer comes first.
    unfinished.feed_with(bytes, |code, end| {
        if code == BELL {
            notify(Note::Attention(None));
        } else if code == RESET {
            notify(Note::Reset);
        } else if code.starts_with(b"\x1b]133;A") {
            notify(Note::Prompt);
        } else if let Some(message) = asking::message(code) {
            notify(Note::Attention(Some(message)));
        }
        match status::hear(code) {
            Some(Heard::Query) => notify(Note::Engine(Event::PtyWrite(status::ANSWER.into()))),
            Some(Heard::Report(report)) => notify(Note::Status(report)),
            None => (),
        }
        let title = code.strip_prefix(b"\x1b]2;").and_then(|t| std::str::from_utf8(t).ok());
        let Some(report) = title.and_then(|t| parse_report(token, t)) else { return };
        match &report {
            Report::Start(text) => {
                *capture = Some(Capture::new(text.is_none()));
                from = end;
            }
            Report::End(_) => {
                if let Some(mut done) = capture.take() {
                    done.add(&bytes[from..end]);
                    captured.push_back(done);
                }
            }
        }
        notify(Note::Shell(report));
    });
    parser.advance(term, bytes);
    if let Some(capture) = capture {
        capture.add(&bytes[from..]);
    }
    if let Some(client) = watcher
        && !*stale
    {
        if room {
            client.push(proto::frame(OUTPUT, &[&tab.to_le_bytes(), bytes]));
        } else {
            *stale = true;
            client.set_lagging();
        }
    }
}

fn read_fd(fd: &OwnedFd, buffer: &mut [u8]) -> io::Result<usize> {
    let n = unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}

/// A program may never read what is typed: give up when the session closes.
fn write_input(fd: &OwnedFd, mut bytes: &[u8], closed: &AtomicBool) {
    while !bytes.is_empty() && !closed.load(Ordering::Acquire) {
        let n = unsafe { libc::write(fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) };
        if n >= 0 {
            bytes = &bytes[n as usize..];
            continue;
        }
        match io::Error::last_os_error().kind() {
            io::ErrorKind::Interrupted => (),
            io::ErrorKind::WouldBlock => {
                let mut fds = [watch_fd(fd.as_raw_fd(), libc::POLLOUT)];
                poll(&mut fds, Some(Duration::from_millis(200)));
            }
            _ => return,
        }
    }
}

fn open_pty(size: Size) -> io::Result<(OwnedFd, OwnedFd)> {
    let (mut master, mut slave) = (0, 0);
    let size = libc::winsize {
        ws_row: size.lines as u16,
        ws_col: size.cols as u16,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let result =
        unsafe { libc::openpty(&mut master, &mut slave, ptr::null_mut(), ptr::null(), &size) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    unsafe {
        for fd in [&master, &slave] {
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }
        let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        // Backspace deletes whole characters.
        let mut mode = std::mem::zeroed();
        if libc::tcgetattr(slave.as_raw_fd(), &mut mode) == 0 {
            mode.c_iflag |= libc::IUTF8;
            libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &mode);
        }
    }
    Ok((master, slave))
}

/// Text to paste. Escape characters are dropped so it cannot end the bracket early.
pub fn paste(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let clean = text.replace(['\x1b', '\x03'], "");
        format!("\x1b[200~{clean}\x1b[201~").into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

fn parse_report(token: &str, title: &str) -> Option<Report> {
    let mut parts = title.strip_prefix("covo;")?.splitn(3, ';');
    if parts.next()? != token {
        return None;
    }
    match (parts.next()?, parts.next()?) {
        ("start", text) => {
            let text = String::from_utf8(decode_base64(text)?).ok()?;
            // Bash may be set to remember even commands with a space in front: we never do.
            let hidden = text.trim().is_empty() || text.starts_with(char::is_whitespace);
            Some(Report::Start((!hidden).then_some(text)))
        }
        ("end", status) => status.parse().ok().map(Report::End),
        _ => None,
    }
}

fn random_token() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Only the user may enter: the socket gives control of every terminal.
pub fn make_runtime_dir() -> io::Result<PathBuf> {
    let dir = proto::runtime_dir();
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    Ok(dir)
}

/// The user's shell.
pub fn user_shell() -> PathBuf {
    std::env::var_os("SHELL").filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/bash".into()).into()
}

/// Make the shell load our hook. False if there is none for it.
fn add_hook(builder: &mut Command, shell: &Path, token: &str) -> io::Result<bool> {
    match shell.file_name().and_then(|n| n.to_str()) {
        Some("bash") => {
            builder.arg("--rcfile").arg(write_hook("hook.bash", BASH_HOOK)?);
        }
        Some("zsh") => {
            // It has no option for this: it reads our file in place of the user's first one,
            // and from there goes on with the user's.
            let file = write_hook("zsh/.zshenv", ZSH_HOOK)?;
            if let Some(folder) = std::env::var_os("ZDOTDIR") {
                builder.env("COVO_ZDOTDIR", folder);
            }
            builder.env("ZDOTDIR", file.parent().expect("it is in a folder"));
        }
        Some("fish") => {
            let file = write_hook("hook.fish", FISH_HOOK)?;
            let file = file.to_string_lossy().replace('\\', "\\\\").replace('\'', "\\'");
            builder.arg("--init-command").arg(format!("source '{file}'"));
        }
        _ => return Ok(false),
    }
    builder.env("COVO_TOKEN", token);
    Ok(true)
}

/// Another shell may be reading it right now, so it is replaced in one go.
fn write_hook(name: &str, text: &str) -> io::Result<PathBuf> {
    let path = make_runtime_dir()?.join(name);
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let new = path.with_file_name(format!(".new-{}", random_token()?));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
    file.write_all(text.as_bytes())?;
    fs::rename(&new, &path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports() {
        assert_eq!(
            parse_report("t", "covo;t;start;bHMgLWw="),
            Some(Report::Start(Some("ls -l".into())))
        );
        assert_eq!(parse_report("t", "covo;t;start;"), Some(Report::Start(None)));
        // " ls"
        assert_eq!(parse_report("t", "covo;t;start;IGxz"), Some(Report::Start(None)));
        assert_eq!(parse_report("t", "covo;t;end;127"), Some(Report::End(127)));
    }

    #[test]
    fn forged_reports_are_ignored() {
        assert_eq!(parse_report("t", "covo;x;start;bHMgLWw="), None);
        assert_eq!(parse_report("t", "user@host: ~"), None);
        assert_eq!(parse_report("t", "covo;t"), None);
    }

    #[test]
    fn paste_cannot_escape_its_bracket() {
        let out = paste("a\x1b[201~rm\n", TermMode::BRACKETED_PASTE);
        assert_eq!(out, b"\x1b[200~a[201~rm\n\x1b[201~");
        assert_eq!(paste("a\nb", TermMode::NONE), b"a\rb");
    }

    /// Run a command and give its exit code and what it left on the screen.
    fn run(command: &str) -> (i32, String) {
        let (tx, rx) = mpsc::channel();
        let size = Size { cols: 80, lines: 24 };
        let session = Session::spawn(Path::new("/bin/bash"), 1, Path::new("/"), Some(command), size, move |note| {
            if let Note::Exited(status) = note {
                let _ = tx.send(status);
            }
        })
        .unwrap();
        let status = rx.recv_timeout(Duration::from_secs(10)).expect("no exit");
        (status, session.tail(3))
    }

    #[test]
    fn output_is_complete_when_the_process_ends() {
        for _ in 0..20 {
            assert_eq!(run("seq 1 5000; exit 3"), (3, "4998\n4999\n5000".into()));
        }
    }

    #[test]
    fn a_child_left_behind_does_not_delay_the_end() {
        let start = Instant::now();
        assert_eq!(run("sleep 30 & echo via; exit 0").0, 0);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    /// Those installed here. In the container of scripts/test-shells.sh all must be.
    fn shells() -> Vec<PathBuf> {
        let find = |name: &str| {
            let places = ["/bin", "/usr/bin", "/usr/local/bin"];
            places.iter().map(|p| Path::new(p).join(name)).find(|p| p.exists())
        };
        let all = std::env::var_os("COVO_ALL_SHELLS").is_some();
        ["bash", "zsh", "fish"]
            .iter()
            .filter_map(|name| {
                let found = find(name);
                assert!(found.is_some() || !all, "{name} is missing");
                found
            })
            .collect()
    }

    /// An interactive shell, answering its questions as the daemon does.
    struct Typed {
        session: Session,
        notes: mpsc::Receiver<Note>,
    }

    impl Typed {
        fn new(shell: &Path) -> Self {
            let (tx, notes) = mpsc::channel();
            let size = Size { cols: 80, lines: 24 };
            let session = Session::spawn(shell, 1, Path::new("/"), None, size, move |note| {
                let _ = tx.send(note);
            })
            .unwrap();
            let shell = Self { session, notes };
            assert!(matches!(shell.next(), Report::End(_)), "no first prompt");
            shell
        }

        fn next(&self) -> Report {
            loop {
                match self.notes.recv_timeout(Duration::from_secs(20)) {
                    Ok(Note::Engine(Event::PtyWrite(text))) => self.session.write(text),
                    Ok(Note::Shell(report)) => return report,
                    Ok(_) => (),
                    Err(_) => panic!("no report. Screen:\n{}", self.session.tail(24)),
                }
            }
        }

        /// Type a command as the daemon does, and give its text and exit code.
        fn run(&self, command: &str) -> (Option<String>, i32) {
            thread::sleep(Duration::from_millis(150));
            let mode = *self.session.screen().term.mode();
            self.enter(command, paste(command, mode))
        }

        fn enter(&self, command: &str, keys: Vec<u8>) -> (Option<String>, i32) {
            let mut bytes = b"\x05\x15".to_vec();
            bytes.extend(keys);
            bytes.push(b'\r');
            self.session.write(bytes);
            let Report::Start(text) = self.next() else { panic!("no start of {command}") };
            let Report::End(status) = self.next() else { panic!("no end of {command}") };
            (text, status)
        }
    }

    #[test]
    fn shells_report_commands() {
        for path in shells() {
            let shell = Typed::new(&path);
            let name = path.display();
            let told = |command: &str, status| (Some(command.to_owned()), status);
            assert_eq!(shell.run("true"), told("true", 0), "{name}");
            assert_eq!(shell.run("sh -c 'exit 7'"), told("sh -c 'exit 7'", 7), "{name}");
            // Again, as the hook must not take it for an old one.
            assert_eq!(shell.run("sh -c 'exit 7'"), told("sh -c 'exit 7'", 7), "{name}");
            let odd = "true 'città %s' \"x\"";
            assert_eq!(shell.run(odd), told(odd, 0), "{name}");
            // Hidden with a space: it ran, and that is all we know.
            // Typed, as fish drops the space from what is pasted.
            thread::sleep(Duration::from_millis(150));
            let hidden = " sh -c 'exit 3'";
            assert_eq!(shell.enter(hidden, hidden.into()), (None, 3), "{name}");
            let two = "echo one\necho two";
            // Bash runs them as two commands, with no prompt in between.
            if !path.ends_with("bash") {
                assert_eq!(shell.run(two), told(two, 0), "{name}");
            }
        }
    }

    #[test]
    fn shells_keep_the_token() {
        for path in shells() {
            let shell = Typed::new(&path);
            // Grep finds nothing.
            assert_eq!(shell.run("env | grep -e COVO_TOKEN -e COVO_ZDOTDIR -e __covo").1, 1, "{}", path.display());
        }
    }

    /// The container has configuration files that leave a mark, and that try to change the
    /// exit code before we see it.
    #[test]
    fn shells_read_the_users_files() {
        let Ok(mark) = std::env::var("COVO_EXPECT_MARK") else { return };
        for path in shells() {
            let shell = Typed::new(&path);
            let name = path.display();
            assert_eq!(shell.run(&format!("test \"$MARK\" = {mark}")).1, 0, "{name}");
            assert_eq!(shell.run("sh -c 'exit 7'").1, 7, "{name}");
        }
    }

    #[test]
    fn saved_commands_run_in_every_shell() {
        for path in shells() {
            let (tx, rx) = mpsc::channel();
            let size = Size { cols: 80, lines: 24 };
            let command = Some("echo ciao; sh -c 'exit 4'");
            let session = Session::spawn(&path, 1, Path::new("/"), command, size, move |note| {
                let _ = tx.send(note);
            })
            .unwrap();
            assert_eq!(session.hook, Hook::None);
            let status = loop {
                match rx.recv_timeout(Duration::from_secs(20)).expect("no exit") {
                    Note::Exited(status) => break status,
                    Note::Engine(Event::PtyWrite(text)) => session.write(text),
                    _ => (),
                }
            };
            assert_eq!(status, 4, "{}", path.display());
            assert!(session.tail(5).contains("ciao"), "{}", path.display());
        }
    }

    #[test]
    fn programs_are_answered_in_order() {
        let (tx, rx) = mpsc::channel();
        let size = Size { cols: 80, lines: 24 };
        let command = r"printf '\a\033]7501;?\a\033[c\033]7501;state=done\a\033]133;A\a\033c'";
        let bash = Path::new("/bin/bash");
        let _session = Session::spawn(bash, 1, Path::new("/"), Some(command), size, move |note| {
            let _ = tx.send(note);
        })
        .unwrap();
        let (mut told, mut answers) = (Vec::new(), Vec::new());
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).expect("no exit") {
                Note::Attention(None) => told.push("bell"),
                Note::Status(_) => told.push("status"),
                Note::Prompt => told.push("prompt"),
                Note::Reset => told.push("reset"),
                Note::Engine(Event::PtyWrite(text)) => answers.push(text),
                Note::Exited(_) => break,
                _ => (),
            }
        }
        assert_eq!(told, ["bell", "status", "prompt", "reset"]);
        assert_eq!(answers.len(), 2, "{answers:?}");
        assert_eq!(answers[0], status::ANSWER);
    }
}

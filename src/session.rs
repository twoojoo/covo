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
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use std::{ptr, thread};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use serde::{Deserialize, Serialize};

use crate::asking::{self, Quiet};
use crate::diary::{Capture, FrozenCapture};
use crate::dump::{BELL, RESET, Unfinished, contents, dump};
use crate::handover::{self, Blobs, Place};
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

    /// Give it a moment to receive the last messages.
    pub fn flush(&self) {
        let queue = self.queue.lock().unwrap();
        let busy = |q: &mut Queue| q.bytes > 0 && !q.closed;
        let _ = self.changed.wait_timeout_while(queue, PATIENCE, busy);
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

    /// Nothing more can be sent to us, but what was already is still read.
    pub fn stop_listening(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Read);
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

type Notify = Arc<dyn Fn(Note) + Send + Sync>;

/// Held while exit statuses must stay where the next program can ask for them.
static EXITS: Mutex<()> = Mutex::new(());

pub fn hold_exits() -> MutexGuard<'static, ()> {
    EXITS.lock().unwrap()
}

pub struct Session {
    /// Terminal id, as the window knows it.
    tab: u64,
    pub shell_pid: i32,
    pub hook: Hook,
    /// Runs one command: there is no prompt to protect from signals.
    one_shot: bool,
    token: String,
    screen: Arc<Mutex<Screen>>,
    master: Arc<OwnedFd>,
    /// Exit status, once it ended.
    exit: Arc<OnceLock<i32>>,
    /// Writing to the first wakes who reads the output, from the second.
    wake: (UnixStream, UnixStream),
    closed: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    notify: Notify,
    /// Missing while paused: then it gathers in `unsent`.
    input: Option<Sender<Vec<u8>>>,
    unsent: Mutex<Vec<u8>>,
    reader: Option<JoinHandle<()>>,
    /// The end was told already, and must not be again.
    told: Arc<AtomicBool>,
    /// Gives back what it could not write.
    writer: Option<JoinHandle<Vec<u8>>>,
}

/// A session on its way to another program.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Frozen {
    pid: i32,
    pub master: RawFd,
    hook: u8,
    one_shot: bool,
    token: String,
    exit: Option<i32>,
    told: bool,
    cols: usize,
    lines: usize,
    contents: Place,
    unfinished: Place,
    received: u64,
    capture: Option<FrozenCapture>,
    captured: Vec<FrozenCapture>,
    unsent: Place,
}

impl Frozen {
    /// Whether this version can make sense of it.
    pub fn check(&self, blobs: &Blobs) -> bool {
        let notify: Notify = Arc::new(|_| ());
        self.master > 2 && self.pid > 0 && Screen::thaw(self, blobs, &notify).term.columns() == self.cols
    }
}

impl Screen {
    fn new(size: Size, notify: &Notify) -> Self {
        Self {
            term: Term::new(Config::default(), &size, Proxy(notify.clone())),
            parser: Processor::new(),
            unfinished: Unfinished::default(),
            watcher: None,
            stale: false,
            received: 0,
            capture: None,
            captured: VecDeque::new(),
        }
    }

    fn thaw(frozen: &Frozen, blobs: &Blobs, notify: &Notify) -> Self {
        let size = Size { cols: frozen.cols.max(2), lines: frozen.lines.max(1) };
        let mut screen = Self::new(size, notify);
        for place in [frozen.contents, frozen.unfinished] {
            screen.parser.advance(&mut screen.term, blobs.get(place));
            screen.unfinished.feed(blobs.get(place));
        }
        screen.received = frozen.received;
        screen.capture = frozen.capture.as_ref().map(|c| Capture::thaw(c, blobs));
        screen.captured = frozen.captured.iter().map(|c| Capture::thaw(c, blobs)).collect();
        screen
    }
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
        Self::spawn_after(b"", shell, tab, folder, command, size, notify)
    }

    /// With something on the screen already.
    pub fn spawn_after(
        before: &[u8],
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
        let shell_pid = builder.spawn()?.id() as i32;
        // It holds the terminal's other end, which must close with the process.
        drop(builder);

        let notify: Notify = Arc::new(notify);
        let mut screen = Screen::new(size, &notify);
        screen.parser.advance(&mut screen.term, before);
        screen.capture = command.is_some().then(Capture::default);
        let mut session = Self {
            tab,
            shell_pid,
            hook: if hooked { Hook::Expected(Instant::now()) } else { Hook::None },
            one_shot: command.is_some(),
            token,
            screen: Arc::new(Mutex::new(screen)),
            master: Arc::new(master),
            exit: Arc::default(),
            wake: UnixStream::pair()?,
            closed: Arc::default(),
            paused: Arc::default(),
            notify,
            input: None,
            unsent: Mutex::default(),
            reader: None,
            told: Arc::default(),
            writer: None,
        };
        session.wait_exit()?;
        session.go_on()?;
        Ok(session)
    }

    /// Learn when the process ends, and how.
    fn wait_exit(&self) -> io::Result<()> {
        let (pid, exit, mut signal) = (self.shell_pid, self.exit.clone(), self.wake.0.try_clone()?);
        thread::spawn(move || {
            let code = unsafe {
                let mut info = std::mem::zeroed();
                let flags = libc::WEXITED | libc::WNOWAIT;
                while libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) < 0
                    && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
                {}
                // From here on, whoever takes over could not ask for it any more.
                let _held = EXITS.lock().unwrap();
                let mut status = 0;
                let code = if libc::waitpid(pid, &mut status, 0) == pid {
                    let status = ExitStatus::from_raw(status);
                    status.code().or(status.signal().map(|n| 128 + n)).unwrap_or(0)
                } else {
                    0
                };
                let _ = exit.set(code);
                code
            };
            let _ = signal.write_all(&[code as u8]);
        });
        Ok(())
    }

    /// Start moving data between the terminal and the rest, or start again after a pause.
    pub fn go_on(&mut self) -> io::Result<()> {
        if self.reader.is_some() {
            return Ok(());
        }
        self.paused.store(false, Ordering::Release);
        let wake = self.wake.1.try_clone()?;
        let (tab, token, master) = (self.tab, self.token.clone(), self.master.clone());
        let (screen, exit, notify) = (self.screen.clone(), self.exit.clone(), self.notify.clone());
        let (closed, paused) = (self.closed.clone(), self.paused.clone());
        let told = self.told.clone();
        self.reader = Some(thread::spawn(move || {
            let stop = || closed.load(Ordering::Acquire) || paused.load(Ordering::Acquire);
            if told.load(Ordering::Acquire) {
                return;
            }
            read_output(tab, &master, wake, &screen, &exit, &stop, &token, &*notify);
            drop(master);
            if !stop() {
                told.store(true, Ordering::Release);
                notify(Note::Exited(exit.get().copied().unwrap_or(0)));
            }
        }));
        let (input, typed) = mpsc::channel::<Vec<u8>>();
        let unsent = std::mem::take(&mut *self.unsent.lock().unwrap());
        if !unsent.is_empty() {
            let _ = input.send(unsent);
        }
        self.input = Some(input);
        let (master, closed, paused) = (self.master.clone(), self.closed.clone(), self.paused.clone());
        self.writer = Some(thread::spawn(move || {
            let stop = || closed.load(Ordering::Acquire) || paused.load(Ordering::Acquire);
            let mut unsent = Vec::new();
            for bytes in typed {
                let sent = if unsent.is_empty() { write_input(&master, &bytes, &stop) } else { 0 };
                unsent.extend_from_slice(&bytes[sent..]);
            }
            unsent
        }));
        Ok(())
    }

    /// Stop between two pieces of output. The program goes on until it fills the terminal's
    /// own buffer, and what is written meanwhile waits. False if it was paused already.
    pub fn pause(&mut self) -> bool {
        let Some(reader) = self.reader.take() else { return false };
        self.paused.store(true, Ordering::Release);
        let _ = (&self.wake.0).write_all(b"p");
        let _ = reader.join();
        self.input = None;
        if let Some(unsent) = self.writer.take().and_then(|w| w.join().ok()) {
            self.unsent.lock().unwrap().splice(0..0, unsent);
        }
        true
    }

    /// Everything about a paused session, to go on in another program.
    pub fn freeze(&self, blobs: &mut Blobs) -> Frozen {
        let mut screen = self.screen();
        let Screen { term, parser, .. } = &mut *screen;
        if parser.sync_bytes_count() > 0 {
            parser.stop_sync(term);
        }
        let (cols, lines) = (term.columns(), term.screen_lines());
        let contents = blobs.put(&dump(term));
        Frozen {
            pid: self.shell_pid,
            master: self.master.as_raw_fd(),
            hook: match self.hook {
                Hook::None => 0,
                Hook::Expected(_) => 1,
                Hook::Working => 2,
            },
            one_shot: self.one_shot,
            token: self.token.clone(),
            exit: self.exit.get().copied(),
            told: self.told.load(Ordering::Acquire),
            cols,
            lines,
            contents,
            unfinished: blobs.put(screen.unfinished.bytes()),
            received: screen.received,
            capture: screen.capture.as_ref().map(|c| c.freeze(blobs)),
            captured: screen.captured.iter().map(|c| c.freeze(blobs)).collect(),
            unsent: blobs.put(&self.unsent.lock().unwrap()),
        }
    }

    /// Go on with a session of the program that ran before in this process.
    pub fn resume(
        tab: u64,
        frozen: Frozen,
        blobs: &Blobs,
        notify: impl Fn(Note) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        handover::keep(frozen.master, false);
        let master = unsafe { OwnedFd::from_raw_fd(frozen.master) };
        let notify: Notify = Arc::new(notify);
        let mut session = Self {
            tab,
            shell_pid: frozen.pid,
            hook: match frozen.hook {
                0 => Hook::None,
                1 => Hook::Expected(Instant::now()),
                _ => Hook::Working,
            },
            one_shot: frozen.one_shot,
            token: frozen.token.clone(),
            screen: Arc::new(Mutex::new(Screen::thaw(&frozen, blobs, &notify))),
            master: Arc::new(master),
            exit: Arc::new(frozen.exit.map(OnceLock::from).unwrap_or_default()),
            wake: UnixStream::pair()?,
            closed: Arc::default(),
            paused: Arc::default(),
            notify,
            input: None,
            unsent: Mutex::new(blobs.get(frozen.unsent).to_vec()),
            reader: None,
            told: Arc::new(frozen.told.into()),
            writer: None,
        };
        if frozen.exit.is_none() {
            session.wait_exit()?;
        }
        session.go_on()?;
        Ok(session)
    }

    pub fn master_fd(&self) -> RawFd {
        self.master.as_raw_fd()
    }

    /// Text and colours of the main screen and its history, to show them again one day.
    pub fn contents(&self) -> Vec<u8> {
        contents(&mut self.screen().term)
    }

    pub fn screen(&self) -> MutexGuard<'_, Screen> {
        self.screen.lock().unwrap()
    }

    /// To read it from another thread.
    pub fn shared_screen(&self) -> Arc<Mutex<Screen>> {
        self.screen.clone()
    }

    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        match &self.input {
            Some(input) => {
                let _ = input.send(bytes.into());
            }
            None => self.unsent.lock().unwrap().extend(bytes.into()),
        }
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

    pub fn unwatch(&self) {
        let mut screen = self.screen();
        screen.watcher = None;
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
        if self.exit.get().is_some() {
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

    /// Output so far of the command that is running.
    pub fn output(&self) -> Option<Capture> {
        self.screen().capture.clone()
    }

    /// Whether the cursor is at a prompt with nothing written after it, as far as can be seen.
    pub fn at_empty_prompt(&self) -> bool {
        let term = &self.screen().term;
        let cursor = term.grid().cursor.point;
        let Some(before) = cursor.column.0.checked_sub(1) else { return false };
        let text = |from, to| {
            let (from, to) = (Point::new(cursor.line, from), Point::new(cursor.line, to));
            term.bounds_to_string(from, to)
        };
        is_prompt(&text(Column(0), Column(before)))
            && text(cursor.column, term.last_column()).trim().is_empty()
    }

    /// Write something of ours below all that the process left, once it has ended.
    pub fn print_end(&self, text: &str) {
        let mut screen = self.screen();
        let Screen { term, parser, watcher, stale, received, .. } = &mut *screen;
        if parser.sync_bytes_count() > 0 {
            parser.stop_sync(term);
        }
        // It may have been killed before it could put things back: the other screen, the
        // mouse, special keys, a part that scrolls by itself.
        let mut out = "\x1b[?1049l\x1b[?1000;1002;1003;1004;1006;2004;1l\x1b>\x1b7\x1b[r\x1b8\x1b[0m".to_owned();
        parser.advance(term, out.as_bytes());
        let cursor = term.grid().cursor.point;
        if cursor.column.0 > 0 {
            out.push_str("\r\n");
        } else if cursor.line.0 > 0 {
            let above = cursor.line - 1;
            let line = term.bounds_to_string(Point::new(above, Column(0)), Point::new(above, term.last_column()));
            // Printed by an interactive bash as it ends.
            if line.trim_end() == "exit" {
                out.push_str("\x1b[A\x1b[2K");
            }
        }
        out.push_str(&format!("\r\n{text}\x1b[0m\x1b[?25l"));
        parser.advance(term, out.as_bytes());
        *received += out.len() as u64;
        if let Some(client) = watcher
            && !*stale
        {
            client.push(proto::frame(OUTPUT, &[&self.tab.to_le_bytes(), out.as_bytes()]));
        }
    }

    /// How the process ended, if it did.
    pub fn exit_code(&self) -> Option<i32> {
        self.exit.get().copied()
    }

    /// The process that all the others in this terminal come from. Once it ended, its number
    /// may belong to another one.
    pub fn root(&self) -> i32 {
        if self.exit.get().is_some() { -1 } else { self.shell_pid }
    }

    /// Changes whenever something is printed.
    pub fn received(&self) -> u64 {
        self.screen().received
    }

    /// What the running program asks, if it stopped to wait for an answer. Only makes sense
    /// once it is quiet.
    pub fn question(&self) -> Option<String> {
        if self.exit.get().is_some() {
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
        if self.exit.get().is_some() {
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
        let ended = self.one_shot && self.exit.get().is_some();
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
        if !self.exit.get().is_some() {
            unsafe { libc::kill(self.shell_pid, libc::SIGHUP) };
        }
        let _ = (&self.wake.0).write_all(b"c");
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

/// Runs until the process ended and its output was read, or it is told to stop.
fn read_output(
    tab: u64,
    master: &OwnedFd,
    mut wake: UnixStream,
    screen: &Mutex<Screen>,
    exit: &OnceLock<i32>,
    stop: &dyn Fn() -> bool,
    token: &str,
    notify: &dyn Fn(Note),
) {
    let mut buffer = vec![0; 65536];
    let mut fds =
        [watch_fd(master.as_raw_fd(), libc::POLLIN), watch_fd(wake.as_raw_fd(), libc::POLLIN)];
    // Set when the process has ended.
    let mut deadline = exit.get().map(|_| Instant::now() + DRAIN);
    loop {
        let sync = screen.lock().unwrap().parser.sync_timeout().sync_timeout();
        let timeout = match deadline {
            Some(_) => Some(Duration::ZERO),
            None => sync.map(|at| at.saturating_duration_since(Instant::now())),
        };
        let ready = poll(&mut fds, timeout);
        if stop() {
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
            // Otherwise it is what is left of a pause.
            if exit.get().is_some() {
                fds[1].fd = -1;
                deadline = Some(Instant::now() + DRAIN);
            }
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

/// A program may never read what is typed: give up when told to. Returns how much it took.
fn write_input(fd: &OwnedFd, bytes: &[u8], stop: &dyn Fn() -> bool) -> usize {
    let mut sent = 0;
    while sent < bytes.len() && !stop() {
        let rest = &bytes[sent..];
        let n = unsafe { libc::write(fd.as_raw_fd(), rest.as_ptr().cast(), rest.len()) };
        if n >= 0 {
            sent += n as usize;
            continue;
        }
        match io::Error::last_os_error().kind() {
            io::ErrorKind::Interrupted => (),
            io::ErrorKind::WouldBlock => {
                let mut fds = [watch_fd(fd.as_raw_fd(), libc::POLLOUT)];
                poll(&mut fds, Some(Duration::from_millis(200)));
            }
            // Nobody will ever read it.
            _ => return bytes.len(),
        }
    }
    sent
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

/// Only what is surely a prompt. Not those with ">": shells also ask for the rest of an
/// unfinished command that way.
fn is_prompt(line: &str) -> bool {
    let mut words = line.split_whitespace().rev();
    let sign = |word: &str| word.ends_with(['$', '%', '#', '❯', '➜', 'λ']);
    // An earlier one means that the last was typed.
    words.next().is_some_and(sign) && !words.any(sign)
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
    fn empty_prompts() {
        for line in ["me@pc:~/dev$ ", "$", "~/dev  main ❯❯ ", "pc% ", "root@pc:/# "] {
            assert!(is_prompt(line), "{line}");
        }
        for line in ["", "  ", "me@pc:~$ ls", "me@pc:~$ echo 5% ", "❯ echo $", "> ", "dquote> "] {
            assert!(!is_prompt(line), "{line}");
        }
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

    #[test]
    fn goes_on_elsewhere() {
        let command = "echo first; while read -r line; do echo \"got $line\"; done";
        let size = Size { cols: 80, lines: 24 };
        let shell = Path::new("/bin/bash");
        let mut session = Session::spawn(shell, 1, Path::new("/"), Some(command), size, |_| ()).unwrap();
        let wait = |session: &Session, text: &str| {
            let start = Instant::now();
            while !session.text().contains(text) {
                assert!(start.elapsed() < Duration::from_secs(10), "no {text}: {}", session.text());
                thread::sleep(Duration::from_millis(5));
            }
        };
        wait(&session, "first");
        assert!(session.pause() && !session.pause());
        session.write(*b"one\r");
        // Not even what it was echoing is lost.
        session.go_on().unwrap();
        wait(&session, "got one");
        session.pause();
        session.write(*b"two\r");

        let mut blobs = Blobs::default();
        let frozen = session.freeze(&mut blobs);
        assert!(frozen.check(&blobs));
        let mut frozen: Frozen = serde_json::from_slice(&serde_json::to_vec(&frozen).unwrap()).unwrap();
        // In the same program each needs its own.
        frozen.master = unsafe { libc::dup(frozen.master) };
        std::mem::forget(session);
        let session = Session::resume(1, frozen, &blobs, |_| ()).unwrap();
        wait(&session, "got two");
        let text = session.text();
        assert!(text.contains("first") && text.matches("got one").count() == 1, "{text}");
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

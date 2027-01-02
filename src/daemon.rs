//! The daemon: owns every terminal and all that must go on without a window.
//! One thread takes all decisions; the others only bring it messages.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use alacritty_terminal::event::{Event, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::TermMode;
use serde::{Deserialize, Serialize};

use crate::ask::{self, Answer, Ask};
use crate::colors::Palette;
use crate::find;
use crate::proto::{
    self, Found, FoundLine, FrameReader, INPUT, JSON, PROTOCOL, REVISION, Reply, Request, Size, State,
    Status,
};
use crate::diary::{self, Capture, Entry, FrozenCapture};
use crate::handover::{self, Blobs};
use crate::reopen::{self, Kept, Terminal};
use crate::ports::{self, Holder, Ports};
use crate::proto::{TabInfo, take_id};
use crate::saved::{Command, Saved, expand, home, move_before, project_of, shorten};
use crate::schedule::{self, Runs};
use crate::status::{Outcome, Records};
use crate::session::{self, Client, Hook, Note, Report, Session, paste};

/// A command names its terminal only after running this long: `cd` and `ls` never do.
const NAMING_DELAY: Duration = Duration::from_millis(1500);
/// How often shells without our hook are checked.
const POLL: Duration = Duration::from_secs(1);
/// The hook reports before the shell has drawn its prompt: let it get ready.
const PROMPT_DELAY: Duration = Duration::from_millis(80);
/// Without the hook, how long a shell takes to be ready.
const SHELL_DELAY: Duration = Duration::from_millis(700);
/// How long the hook may take to report the first prompt, before doing without it.
const HOOK_LIMIT: Duration = Duration::from_secs(10);
/// Longest pause before a kept-alive command starts again.
const MAX_RETRY_SECS: u64 = 30;
/// A run this long counts as working, so the next pause is short again.
const STEADY: Duration = Duration::from_secs(60);
/// A bell this soon after a key is about the key: nothing to complete, end of the text…
const KEY_BELL: Duration = Duration::from_secs(2);
/// How long to wait before passing on a bell, in case the command was about to end.
const CALL_DELAY: Duration = Duration::from_millis(500);
/// After a command ended, Enter was still meant for it for this long: do not run it again.
const ENTER_DELAY: Duration = Duration::from_secs(1);
/// Shortest time between two notifications about what a program says of itself.
const STATUS_PAUSE: Duration = Duration::from_secs(5);
/// How many times a quiet program is checked: it may start waiting a little after asking.
const CHECKS: u8 = 2;
/// After starting or waking up, in seconds: let the network come back first.
const SETTLE: i64 = 30;
/// Seconds missing between two checks when the computer was asleep.
const ASLEEP: i64 = 60;
/// Failures in a row before bothering the user about a kept-alive command.
const NOTIFY_AFTER: u32 = 5;
/// How often the terminals are written down, to open them again after a shutdown.
const SAVE_EVERY: Duration = Duration::from_secs(15);

/// How long a closed terminal can come back, if the window never says it is over.
const DISCARD_LIMIT: Duration = Duration::from_secs(60);
/// Lines shown of each terminal that has the text looked for.
const FOUND_LINES: usize = 5;

enum Message {
    Connected(UnixStream),
    Request(u64, Request),
    /// From the command line.
    Ask(Ask, Sender<Answer>),
    Input(u64, u64, Vec<u8>),
    Disconnected(u64),
    /// The window received everything after falling behind.
    CaughtUp(u64),
    /// From the session with this number.
    Note(u64, Note),
    Problem(String),
    DiaryChanged,
}

#[derive(Serialize, Deserialize)]
enum Timer {
    Name { tab: u64, serial: u64 },
    RunAgain { tab: u64 },
    Retry { tab: u64, session: u64 },
    Type { tab: u64 },
    Poll,
}

struct Tab {
    id: u64,
    session: Session,
    /// Changes when the process is replaced, so that late messages are recognized.
    session_number: u64,
    size: Size,
    status: Status,
    /// Counts commands, to tell whether a delayed action still applies.
    serial: u64,
    /// Command shown as the name, and the one that restart runs.
    command: Option<String>,
    /// Command running now, or the last one that ran.
    current: Option<String>,
    custom_name: Option<String>,
    stops: u32,
    restarting: bool,
    /// Set when the terminal only exists to run a saved command.
    saved: Option<Command>,
    started: Instant,
    /// Whether anything was ever typed in it.
    used: bool,
    /// Last known one: it cannot be asked any more once the process ended.
    folder: Option<PathBuf>,
    hidden: bool,
    /// Not for saved commands, which have their own.
    project: Option<u64>,
    asking: Asking,
    program: Program,
    /// The running command, for the diary.
    draft: Option<Draft>,
    /// To write at the first prompt, and whether to run it as well.
    text: Option<(String, bool)>,
    /// There may be something half typed at the prompt.
    typing: bool,
    /// The next command is ours, to change folder: as if it never ran.
    moving: bool,
    ports: Vec<u16>,
    /// Something typed in it was hidden from the history, so its text must not be kept.
    secret: bool,
    /// Opened again after a shutdown, and nothing was run in it since.
    reopened: Option<Reopened>,
    /// The user closed it, and may still change their mind.
    discarded: Option<Instant>,
    /// What the last command printed.
    last: Option<Capture>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Reopened {
    text: Vec<u8>,
    running: Option<String>,
}

/// A terminal on its way to the next version of this program. Times are in milliseconds
/// since they happened.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct FrozenTab {
    id: u64,
    session: session::Frozen,
    session_number: u64,
    size: (usize, usize),
    status: Option<Status>,
    serial: u64,
    command: Option<String>,
    current: Option<String>,
    custom_name: Option<String>,
    stops: u32,
    restarting: bool,
    saved: Option<Command>,
    started: u64,
    used: bool,
    folder: Option<PathBuf>,
    hidden: bool,
    project: Option<u64>,
    called: Option<String>,
    question: Option<String>,
    blocked: Option<String>,
    told: Option<String>,
    records: Records,
    speaks: bool,
    seen: bool,
    outcome_told: bool,
    draft: Option<(u64, u64, String, Option<PathBuf>)>,
    text: Option<(String, bool)>,
    /// Missing when it comes from a version that did not know.
    typing: Option<bool>,
    ports: Vec<u16>,
    secret: bool,
    reopened: Option<Reopened>,
    last: Option<FrozenCapture>,
}

/// Everything the next version needs to go on from here. Fields may be added, with a
/// default; if one changes meaning, `FORMAT` must go up.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Frozen {
    format: u32,
    listener: RawFd,
    questions: RawFd,
    lock: RawFd,
    tabs: Vec<FrozenTab>,
    selected: Option<u64>,
    kept: Vec<u64>,
    retries: Vec<(u64, u32)>,
    failures: Vec<(u64, String)>,
    diary_changes: u64,
    last_entry: u64,
    checked: i64,
    settled: i64,
    dark: bool,
    last_number: u64,
    /// Milliseconds left.
    timers: Vec<(u64, Timer)>,
}

const FORMAT: u32 = 1;

fn ago(millis: u64) -> Instant {
    let now = Instant::now();
    now.checked_sub(Duration::from_millis(millis)).unwrap_or(now)
}

struct Draft {
    id: u64,
    started: Instant,
    command: String,
    folder: Option<PathBuf>,
}

/// What the running command says of itself with OSC 7501.
#[derive(Default)]
struct Program {
    records: Records,
    /// It does, so there is no need to guess.
    speaks: bool,
    /// The user knows how it ended, or was told.
    seen: bool,
    told: bool,
    changed: Option<Instant>,
    notified: Option<Instant>,
}

impl Program {
    /// Change what it said, noting whether the outcome is a new one.
    fn change(&mut self, change: impl FnOnce(&mut Records)) {
        let before = self.records.outcome();
        change(&mut self.records);
        self.changed = Some(Instant::now());
        if self.records.outcome() != before {
            self.seen = false;
            self.told = false;
        }
    }

    fn outcome(&self) -> Option<Outcome> {
        self.records.outcome().filter(|_| !self.seen)
    }
}

/// Whether the running command waits for the user.
#[derive(Default)]
struct Asking {
    /// It said so by itself, with a bell or a message. Holds until the user types.
    called: Option<String>,
    called_at: Option<Instant>,
    /// Found by looking at it. Holds until it prints something else.
    question: Option<String>,
    /// It said so with OSC 7501. Holds until it says otherwise.
    blocked: Option<String>,
    /// What the user was told last, not to repeat it.
    told: Option<String>,
    /// Output seen at the last check, and checks since then.
    received: u64,
    checks: u8,
    typed: Option<Instant>,
}

impl Asking {
    fn now(&self) -> Option<&String> {
        self.blocked.as_ref().or(self.called.as_ref()).or(self.question.as_ref())
    }

    /// False if it was not the user.
    fn typed(&mut self, bytes: &[u8]) -> bool {
        // Not a key: the window gained or lost the focus.
        if matches!(bytes, b"\x1b[I" | b"\x1b[O") {
            return false;
        }
        self.typed = Some(Instant::now());
        self.called = None;
        // Until Enter, the question is the same.
        if bytes.contains(&b'\r') {
            self.question = None;
            if self.blocked.is_none() {
                self.told = None;
            }
        }
        true
    }

    /// Something to tell the user, once per question. An answer half typed adds to it.
    fn news(&mut self) -> Option<String> {
        let now = self.now()?.clone();
        if self.told.as_ref().is_some_and(|told| now.starts_with(told.as_str())) {
            return None;
        }
        self.told = Some(now.clone());
        Some(now)
    }
}

impl Tab {
    fn name(&self) -> String {
        let command =
            || self.command.as_ref().map(|c| c.lines().next().unwrap_or_default().to_owned());
        let saved = || self.saved.as_ref().map(|s| s.name().to_owned());
        self.custom_name
            .clone()
            .or_else(saved)
            .or_else(command)
            .unwrap_or_else(|| "Terminal".into())
    }

    fn info(&mut self) -> TabInfo {
        self.folder = self.session.cwd().or(self.folder.take());
        let running_or_saved = self.session.hook != Hook::None || self.saved.is_some();
        TabInfo {
            id: self.id,
            name: self.name(),
            custom_name: self.custom_name.clone(),
            status: self.status,
            folder: self.folder.clone(),
            command: self.command.clone(),
            // Shells without the hook give process names, not commands safe to run again.
            can_restart: running_or_saved && self.command.is_some(),
            saved: self.saved.as_ref().map(|s| s.id),
            stops: self.stops,
            hidden: self.hidden,
            project: self.saved.as_ref().map_or(self.project, |s| s.project),
            asking: self.asking.now().filter(|_| self.running()).cloned(),
            outcome: if self.ended() && self.status == Status::Idle {
                let news = self.stops == 0 && !self.program.seen;
                news.then_some(Outcome { failed: false, text: None })
            } else {
                self.program.outcome()
            },
            ports: self.ports.clone(),
            root: self.session.root(),
            used: self.used,
        }
    }

    fn update_blocked(&mut self) {
        self.asking.blocked = self.program.records.blocked().map(str::to_owned);
        if self.asking.blocked.is_none() {
            // The next time is news, even with the same words.
            self.asking.told = None;
        }
    }

    /// For programs that do not tell.
    fn look_for_question(&mut self) {
        let received = self.session.received();
        let asking = &mut self.asking;
        if received != asking.received {
            asking.received = received;
            asking.checks = 0;
            asking.question = None;
        } else if asking.checks < CHECKS {
            asking.checks += 1;
            asking.question = self.session.question();
        }
    }

    fn saved_id(&self) -> Option<u64> {
        self.saved.as_ref().map(|s| s.id)
    }

    fn running(&self) -> bool {
        self.status == Status::Running
    }

    /// Its saved command ended, and it stays open only to show the output.
    fn ended(&self) -> bool {
        self.saved.is_some() && matches!(self.status, Status::Idle | Status::Failed(_))
    }

    fn interrupt(&mut self) {
        if self.running() {
            let signal = match self.stops {
                0 => libc::SIGINT,
                1 => libc::SIGTERM,
                _ => libc::SIGKILL,
            };
            self.stops += 1;
            self.session.signal(signal);
        }
    }
}

struct Daemon {
    tx: Sender<Message>,
    timers: Vec<(Instant, Timer)>,
    tabs: Vec<Tab>,
    selected: Option<u64>,
    saved: Saved,
    kept: HashSet<u64>,
    /// Those to start again after a shutdown, as they are on disk.
    lasting: reopen::Lasting,
    /// How many times in a row each kept-alive command stopped early.
    retries: HashMap<u64, u32>,
    failures: HashMap<u64, String>,
    diary: diary::Writer,
    diary_changes: u64,
    last_entry: u64,
    runs: Runs,
    ports: Ports,
    store: reopen::Store,
    stored: Instant,
    sockets: Sockets,
    /// Asked to become another version, which is done between two messages.
    update: bool,
    /// Who asked is waiting to know why it did not, if so.
    asked: bool,
    update_problem: Option<String>,
    /// Not to be tried again each time a window connects.
    update_failed: bool,
    /// Time of the last check of scheduled commands, and when they may start again.
    checked: i64,
    settled: i64,
    client: Option<Arc<Client>>,
    /// The last search asked for: the others are of no use any more.
    searching: Arc<AtomicU64>,
    /// What the window knows, to send only changes.
    sent: Option<State>,
    /// Sent after the state, which must include the terminal.
    select: Option<u64>,
    dark: bool,
    last_number: u64,
    quit: bool,
    /// Found while starting, for the first window.
    problem: Option<String>,
    /// Tells the service manager whether to start us at login.
    at_login: Sender<bool>,
}

static TERMINATED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_terminate(_: i32) {
    TERMINATED.store(true, Ordering::Relaxed);
}

/// What makes this the daemon, and not just any process.
pub struct Sockets {
    pub listener: UnixListener,
    pub questions: UnixListener,
    /// Held as long as a daemon lives.
    pub lock: File,
}

/// Serve until asked to shut down. `login` is set for the first run since the user logged in.
pub fn run(sockets: Sockets, saved: PathBuf, data: PathBuf, login: bool) -> io::Result<()> {
    let (mut daemon, rx) = Daemon::new(sockets, saved, data)?;
    daemon.reopen();
    if login {
        daemon.launch_at_login();
    }
    daemon.launch_kept();
    daemon.serve(rx);
    Ok(())
}

/// Go on from where the previous version left, in this same process.
pub fn resume(state: impl Read, saved: PathBuf, data: PathBuf) -> io::Result<()> {
    let (frozen, blobs) = handover::read::<Frozen>(state)?;
    for fd in [frozen.listener, frozen.questions, frozen.lock] {
        handover::keep(fd, false);
    }
    let sockets = unsafe {
        Sockets {
            listener: UnixListener::from_raw_fd(frozen.listener),
            questions: UnixListener::from_raw_fd(frozen.questions),
            lock: File::from_raw_fd(frozen.lock),
        }
    };
    let (mut daemon, rx) = Daemon::new(sockets, saved, data)?;
    daemon.thaw(frozen, &blobs);
    daemon.serve(rx);
    Ok(())
}

/// Whether this version can go on from there. It must not touch anything.
pub fn check(state: impl Read) -> bool {
    handover::read::<Frozen>(state).is_ok_and(|(frozen, blobs)| {
        frozen.format == FORMAT && frozen.tabs.iter().all(|t| t.session.check(&blobs))
    })
}

impl Daemon {
    fn new(sockets: Sockets, saved: PathBuf, data: PathBuf) -> io::Result<(Self, Receiver<Message>)> {
        let (tx, rx) = mpsc::channel();
        let terminate = on_terminate as extern "C" fn(i32);
        // The service manager sends both, one right after the other.
        for signal in [libc::SIGTERM, libc::SIGHUP] {
            unsafe { libc::signal(signal, terminate as libc::sighandler_t) };
        }
        let listener = sockets.listener.try_clone()?;
        thread::spawn({
            let tx = tx.clone();
            move || {
                for stream in listener.incoming().flatten() {
                    if tx.send(Message::Connected(stream)).is_err() {
                        break;
                    }
                }
            }
        });
        ask::serve(sockets.questions.try_clone()?, {
            let tx = tx.clone();
            move |ask| {
                let (answer, answers) = mpsc::channel();
                tx.send(Message::Ask(ask, answer)).ok()?;
                answers.recv().ok()
            }
        });
        let (saved, problem) = Saved::load(saved);
        // One thread, so that the last change wins.
        let (at_login, changes) = mpsc::channel();
        thread::spawn({
            let tx = tx.clone();
            move || {
                for on in changes {
                    if let Err(error) = start_at_login(on) {
                        let text = format!("Could not change start at login: {error}");
                        let _ = tx.send(Message::Problem(text));
                    }
                }
            }
        });
        let diary = diary::Writer::new(data.join("diary"), saved.diary_days, {
            let tx = tx.clone();
            move |result| {
                let _ = tx.send(match result {
                    Ok(()) => Message::DiaryChanged,
                    Err(error) => Message::Problem(format!("Could not write the history: {error}")),
                });
            }
        });
        let daemon = Self {
            tx,
            timers: vec![(Instant::now() + POLL, Timer::Poll)],
            tabs: Vec::new(),
            selected: None,
            saved,
            kept: HashSet::new(),
            lasting: reopen::Lasting::load(data.join("kept.json")),
            retries: HashMap::new(),
            failures: HashMap::new(),
            diary,
            diary_changes: 0,
            last_entry: 0,
            runs: Runs::load(data.join("runs.json")),
            ports: Ports::default(),
            store: reopen::Store::new(data.join("terminals")),
            stored: Instant::now(),
            sockets,
            update: false,
            asked: false,
            update_problem: None,
            update_failed: false,
            checked: schedule::now(),
            settled: schedule::now() + SETTLE,
            client: None,
            searching: Arc::default(),
            sent: None,
            select: None,
            dark: false,
            last_number: 0,
            quit: false,
            problem: problem.map(|p| format!("Saved commands are unreadable, set aside in {p}")),
            at_login,
        };
        // The file may have been edited by hand.
        if daemon.saved.needs_login() {
            let _ = daemon.at_login.send(true);
        }
        Ok((daemon, rx))
    }

    // ---- Becoming another version ----------------------------------------

    /// Only returns if it stays this version, with everything as it was.
    fn become_new(&mut self, rx: &Receiver<Message>) {
        let program = match handover::is_replaced().and_then(|new| Ok((new, handover::program()?))) {
            Ok((true, program)) => program,
            Ok((false, _)) => return,
            Err(error) => return self.not_updated(error),
        };
        // Before the last message, which would wait behind their output.
        self.tabs.iter_mut().for_each(|t| {
            t.session.pause();
        });
        if let Some(client) = &self.client {
            client.push(proto::json(&Reply::Updating));
            client.flush();
            client.stop_listening();
        }
        // Down to the last key typed in it.
        let start = Instant::now();
        while self.client.is_some() && start.elapsed() < Duration::from_secs(1) {
            match rx.recv_timeout(Duration::from_millis(50)) {
                // It connects again, to the new version.
                Ok(Message::Connected(_)) | Err(_) => (),
                Ok(message) => self.handle(message),
            }
        }
        if let Some(client) = self.client.take() {
            client.close();
        }
        // What they had already said must be dealt with, which may start others.
        loop {
            let paused = self.tabs.iter_mut().filter_map(|t| t.session.pause().then_some(())).count();
            let mut said = 0;
            while let Ok(message) = rx.try_recv() {
                if !matches!(message, Message::Connected(_)) {
                    self.handle(message);
                }
                said += 1;
            }
            if self.quit {
                return;
            }
            if paused == 0 && said == 0 {
                break;
            }
        }
        self.diary.flush();
        let held = session::hold_exits();
        let error = match self.freeze() {
            Ok(state) => match handover::check(&program, &state) {
                Ok(()) => handover::replace(&program, &state, &self.files()),
                Err(error) => error,
            },
            Err(error) => error,
        };
        drop(held);
        for tab in &mut self.tabs {
            if let Err(error) = tab.session.go_on() {
                eprintln!("terminal {}: {error}", tab.id);
            }
        }
        self.not_updated(error);
    }

    fn not_updated(&mut self, error: io::Error) {
        eprintln!("could not update: {error}");
        (self.update, self.update_failed) = (false, true);
        if std::mem::take(&mut self.asked) {
            self.update_problem = Some(error.to_string());
        }
    }

    /// Those that the next version needs open.
    fn files(&self) -> Vec<RawFd> {
        let sockets = [
            self.sockets.listener.as_raw_fd(),
            self.sockets.questions.as_raw_fd(),
            self.sockets.lock.as_raw_fd(),
        ];
        sockets.into_iter().chain(self.tabs.iter().map(|t| t.session.master_fd())).collect()
    }

    fn freeze(&self) -> io::Result<File> {
        let mut blobs = Blobs::default();
        let now = Instant::now();
        let age = |at: Instant| now.saturating_duration_since(at).as_millis() as u64;
        let tabs = self.tabs.iter().map(|t| FrozenTab {
            id: t.id,
            session: t.session.freeze(&mut blobs),
            session_number: t.session_number,
            size: (t.size.cols, t.size.lines),
            status: Some(t.status),
            serial: t.serial,
            command: t.command.clone(),
            current: t.current.clone(),
            custom_name: t.custom_name.clone(),
            stops: t.stops,
            restarting: t.restarting,
            saved: t.saved.clone(),
            started: age(t.started),
            used: t.used,
            folder: t.folder.clone(),
            hidden: t.hidden,
            project: t.project,
            called: t.asking.called.clone(),
            question: t.asking.question.clone(),
            blocked: t.asking.blocked.clone(),
            told: t.asking.told.clone(),
            records: t.program.records.clone(),
            speaks: t.program.speaks,
            seen: t.program.seen,
            outcome_told: t.program.told,
            draft: t.draft.as_ref().map(|d| (d.id, age(d.started), d.command.clone(), d.folder.clone())),
            text: t.text.clone(),
            typing: Some(t.typing),
            ports: t.ports.clone(),
            secret: t.secret,
            reopened: t.reopened.as_ref().map(|r| Reopened {
                text: r.text.clone(),
                running: r.running.clone(),
            }),
            last: t.last.as_ref().map(|l| l.freeze(&mut blobs)),
        });
        let left = |at: Instant| at.saturating_duration_since(now).as_millis() as u64;
        let timer = |timer: &Timer| match *timer {
            Timer::Name { tab, serial } => Timer::Name { tab, serial },
            Timer::RunAgain { tab } => Timer::RunAgain { tab },
            Timer::Retry { tab, session } => Timer::Retry { tab, session },
            Timer::Type { tab } => Timer::Type { tab },
            Timer::Poll => Timer::Poll,
        };
        let frozen = Frozen {
            format: FORMAT,
            listener: self.sockets.listener.as_raw_fd(),
            questions: self.sockets.questions.as_raw_fd(),
            lock: self.sockets.lock.as_raw_fd(),
            tabs: tabs.collect(),
            selected: self.selected,
            kept: self.kept.iter().copied().collect(),
            retries: self.retries.iter().map(|(k, v)| (*k, *v)).collect(),
            failures: self.failures.iter().map(|(k, v)| (*k, v.clone())).collect(),
            diary_changes: self.diary_changes,
            last_entry: self.last_entry,
            checked: self.checked,
            settled: self.settled,
            dark: self.dark,
            last_number: self.last_number,
            timers: self.timers.iter().map(|(at, t)| (left(*at), timer(t))).collect(),
        };
        handover::write(&frozen, &blobs)
    }

    fn thaw(&mut self, frozen: Frozen, blobs: &Blobs) {
        for t in frozen.tabs {
            let tx = self.tx.clone();
            let number = t.session_number;
            let session = Session::resume(t.id, t.session, blobs, move |note| {
                let _ = tx.send(Message::Note(number, note));
            });
            let session = match session {
                Ok(session) => session,
                Err(error) => {
                    eprintln!("terminal {} was lost: {error}", t.id);
                    continue;
                }
            };
            let received = session.received();
            self.tabs.push(Tab {
                id: t.id,
                session,
                session_number: number,
                size: Size { cols: t.size.0.max(2), lines: t.size.1.max(1) },
                status: t.status.unwrap_or(Status::Idle),
                serial: t.serial,
                command: t.command,
                current: t.current,
                custom_name: t.custom_name,
                stops: t.stops,
                restarting: t.restarting,
                saved: t.saved,
                started: ago(t.started),
                used: t.used,
                folder: t.folder,
                hidden: t.hidden,
                project: t.project,
                asking: Asking {
                    called: t.called,
                    question: t.question,
                    received,
                    blocked: t.blocked,
                    told: t.told,
                    ..Default::default()
                },
                program: Program {
                    records: t.records,
                    speaks: t.speaks,
                    seen: t.seen,
                    told: t.outcome_told,
                    ..Default::default()
                },
                draft: t.draft.map(|(id, started, command, folder)| Draft {
                    id,
                    started: ago(started),
                    command,
                    folder,
                }),
                text: t.text,
                typing: t.typing.unwrap_or(t.used),
                moving: false,
                ports: t.ports,
                secret: t.secret,
                reopened: t.reopened,
                // Gone with the window, which leaves before an update.
                discarded: None,
                last: t.last.map(|l| Capture::thaw(&l, blobs)),
            });
        }
        self.selected = frozen.selected;
        self.kept = frozen.kept.into_iter().collect();
        self.retries = frozen.retries.into_iter().collect();
        self.failures = frozen.failures.into_iter().collect();
        self.diary_changes = frozen.diary_changes;
        self.last_entry = frozen.last_entry;
        self.checked = frozen.checked;
        self.settled = frozen.settled;
        self.dark = frozen.dark;
        self.last_number = frozen.last_number;
        let timers = frozen.timers.into_iter().filter(|t| !matches!(t.1, Timer::Poll));
        let now = Instant::now();
        self.timers.extend(timers.map(|(left, timer)| (now + Duration::from_millis(left), timer)));
    }

    // ---- Opening terminals again -----------------------------------------

    fn store_terminals(&mut self) {
        self.stored = Instant::now();
        if !self.saved.reopen {
            return;
        }
        let keep_text = self.saved.diary_days > 0;
        // Saved commands have their own ways to start again.
        let worth = |t: &&Tab| t.saved.is_none() && t.used && t.discarded.is_none();
        let terminals = self.tabs.iter().filter(worth).map(|t| {
            let running = t.draft.as_ref().filter(|_| t.running()).map(|d| d.command.clone());
            let terminal = Terminal {
                id: t.id,
                name: t.custom_name.clone(),
                command: t.command.clone(),
                running: running.or_else(|| t.reopened.as_ref()?.running.clone()),
                // At logout its shell may be gone already.
                folder: t.session.cwd().or_else(|| self.store.folder(t.id)).or(t.folder.clone()),
                project: t.project,
            };
            // Without the hook there is no telling what was meant to be hidden.
            let kept = keep_text && !t.secret && t.session.hook == Hook::Working;
            let version = if t.reopened.is_some() { 0 } else { t.session.received() };
            (terminal, kept.then_some(version))
        });
        let text = |id: u64| {
            let Some(tab) = self.tabs.iter().find(|t| t.id == id) else { return Vec::new() };
            // As it was, or each time there would be one more empty prompt.
            tab.reopened.as_ref().map_or_else(|| tab.session.contents(), |r| r.text.clone())
        };
        if let Err(error) = self.store.save(self.selected, terminals.collect(), text) {
            eprintln!("could not remember the terminals: {error}");
        }
    }

    /// The terminals of the last time, each with what it showed.
    fn reopen(&mut self) {
        if !self.saved.reopen {
            return;
        }
        let list = self.store.load();
        let when = schedule::past(list.at, schedule::now());
        for old in list.terminals {
            let folder = old.folder.filter(|f| f.is_dir()).unwrap_or_else(home);
            let text = self.store.text(old.id);
            let mut before = text.clone();
            if !text.is_empty() {
                before.extend(format!("\x1b[0m\r\n\x1b[2m── Restored from {when} ──\x1b[0m\r\n").bytes());
            }
            let project = self.known(old.project);
            let Some(id) = self.open_after(&before, folder, None, project, true) else { continue };
            if list.selected == Some(old.id) {
                self.selected = Some(id);
            }
            if let Some(tab) = self.tab(id) {
                tab.used = true;
                tab.custom_name = old.name;
                tab.command = old.command;
                tab.reopened = Some(Reopened { text, running: old.running.clone() });
            }
            if let Some(command) = old.running {
                self.type_later(id, command, false);
            }
        }
        self.select = None;
    }

    fn serve(&mut self, rx: Receiver<Message>) {
        while !self.quit {
            let next = self.timers.iter().map(|(at, _)| *at).min();
            let wait = next.map_or(POLL, |at| at.saturating_duration_since(Instant::now()));
            let message = rx.recv_timeout(wait);
            // The session is over and everything is being stopped: that is not news.
            if TERMINATED.load(Ordering::Relaxed) {
                self.finish();
                break;
            }
            match message {
                Ok(message) => self.handle(message),
                Err(RecvTimeoutError::Timeout) => (),
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let now = Instant::now();
            let (due, later) =
                std::mem::take(&mut self.timers).into_iter().partition(|(at, _)| *at <= now);
            self.timers = later;
            for (_, timer) in due {
                self.elapsed(timer);
            }
            self.remember_kept();
            self.send_state();
            if std::mem::take(&mut self.update) {
                self.become_new(&rx);
            }
        }
    }

    fn after(&mut self, delay: Duration, timer: Timer) {
        self.timers.push((Instant::now() + delay, timer));
    }

    fn number(&mut self) -> u64 {
        self.last_number += 1;
        self.last_number
    }

    fn tab(&mut self, id: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    fn reply(&self, reply: &Reply) {
        if let Some(client) = &self.client {
            client.push(proto::json(reply));
        }
    }

    fn problem(&self, text: String) {
        if self.client.is_some() {
            self.reply(&Reply::Problem { text });
        } else {
            notify_desktop("Covo", &text);
        }
    }

    fn send_state(&mut self) {
        if self.client.is_none() {
            return;
        }
        let state = self.state();
        if self.sent.as_ref() != Some(&state) {
            self.sent = Some(state.clone());
            self.reply(&Reply::State(state));
        }
        if let Some(id) = self.select.take() {
            self.reply(&Reply::Select { id });
        }
    }

    fn state(&mut self) -> State {
        let mut failures: Vec<_> = self.failures.iter().map(|(k, v)| (*k, v.clone())).collect();
        failures.sort();
        let mut kept: Vec<_> = self.kept.iter().copied().collect();
        kept.sort();
        State {
            tabs: self.tabs.iter_mut().filter(|t| t.discarded.is_none()).map(Tab::info).collect(),
            selected: self.selected,
            commands: self.saved.commands.clone(),
            projects: self.saved.projects.clone(),
            folders: Vec::new(),
            close_unused_secs: self.saved.close_unused_secs,
            kept,
            failures,
            next: self.scheduled().filter_map(|(id, at)| Some((id, at?.max(self.settled)))).collect(),
            diary_days: self.saved.diary_days,
            diary: self.diary_changes,
            reopen: self.saved.reopen,
        }
    }

    // ---- Messages --------------------------------------------------------

    fn handle(&mut self, message: Message) {
        let current = |n: u64| self.client.as_ref().is_some_and(|c| c.number == n);
        match message {
            Message::Connected(stream) => {
                if let Err(error) = self.connect(stream) {
                    eprintln!("connection failed: {error}");
                }
            }
            Message::Request(from, request) if current(from) => self.request(request),
            Message::Input(from, id, bytes) if current(from) => {
                if let Some(tab) = self.tab(id) {
                    if tab.ended() {
                        if bytes == b"\r" && tab.started.elapsed() >= ENTER_DELAY {
                            self.run_again(id);
                        }
                        return;
                    }
                    if tab.asking.typed(&bytes) {
                        tab.used = true;
                        tab.typing = true;
                        tab.program.seen = true;
                    }
                    tab.session.write(bytes);
                }
            }
            Message::Disconnected(from) if current(from) => {
                if let Some(client) = self.client.take() {
                    client.close();
                }
                // Nobody is left to ask for them back.
                self.close_discarded(Duration::ZERO);
            }
            Message::CaughtUp(from) if current(from) => {
                if let Some(client) = self.client.clone() {
                    for tab in &self.tabs {
                        if tab.session.is_stale() {
                            tab.session.watch(&client);
                        }
                    }
                }
            }
            Message::Note(number, note) => {
                let tab = self.tabs.iter().position(|t| t.session_number == number);
                if let Some(index) = tab {
                    self.note(index, note);
                }
            }
            Message::Ask(Ask::Update, answer) => {
                let _ = answer.send(match (self.update_problem.take(), handover::is_replaced()) {
                    (Some(text), _) => Answer::Problem { text },
                    (_, Ok(false)) => Answer::Already,
                    (_, Ok(true)) => {
                        (self.update, self.asked) = (true, true);
                        Answer::Done
                    }
                    (_, Err(error)) => Answer::Problem { text: error.to_string() },
                });
            }
            Message::Ask(ask, answer) => {
                let _ = answer.send(self.answer(ask));
            }
            Message::Problem(text) => self.problem(text),
            Message::DiaryChanged => self.diary_changes += 1,
            // From a window that was replaced.
            _ => (),
        }
    }

    /// The latest window wins: the app itself never runs twice.
    fn connect(&mut self, stream: UnixStream) -> io::Result<()> {
        let number = self.number();
        let tx = self.tx.clone();
        let reader = stream.try_clone()?;
        let client = Client::new(number, stream, move || {
            let _ = tx.send(Message::CaughtUp(number));
        })?;
        let tx = self.tx.clone();
        thread::spawn(move || {
            let mut frames = FrameReader::new(reader);
            while let Ok((kind, payload)) = frames.read() {
                let message = match kind {
                    JSON => match serde_json::from_slice(payload) {
                        Ok(request) => Message::Request(number, request),
                        // From a newer window: it knows our version and copes.
                        Err(error) => {
                            eprintln!("unknown request: {error}");
                            continue;
                        }
                    },
                    INPUT => match take_id(payload) {
                        Some((id, bytes)) => Message::Input(number, id, bytes.to_vec()),
                        None => continue,
                    },
                    _ => continue,
                };
                if tx.send(message).is_err() {
                    break;
                }
            }
            let _ = tx.send(Message::Disconnected(number));
        });
        if let Some(old) = self.client.replace(client) {
            old.close();
        }
        self.sent = None;
        self.select = None;
        self.reply(&Reply::Hello { protocol: PROTOCOL, revision: REVISION });
        if let Some(problem) = self.problem.take() {
            self.problem(problem);
        }
        Ok(())
    }

    fn request(&mut self, request: Request) {
        match request {
            Request::Watch { id } => {
                let client = self.client.clone();
                if let (Some(tab), Some(client)) = (self.tab(id), client) {
                    tab.session.watch(&client);
                    self.selected = Some(id);
                }
            }
            Request::Resize { id, cols, lines, width, height } => {
                if let Some(tab) = self.tab(id) {
                    let size = Size {
                        cols: cols.clamp(2, 2000).into(),
                        lines: lines.clamp(1, 1000).into(),
                    };
                    tab.size = size;
                    tab.session.resize(size, width, height);
                }
            }
            Request::Theme { dark } => self.dark = dark,
            Request::Open { folder, project, text } => {
                let folder = folder.filter(|d| d.is_dir()).unwrap_or_else(home);
                let id = self.open(folder, None, self.known(project), true);
                if let (Some(id), Some(text)) = (id, text.filter(|t| !t.is_empty())) {
                    self.type_later(id, text, false);
                }
            }
            Request::Launch { command } => self.launch(command),
            Request::Close { id } => {
                self.release(id);
                self.close(id);
            }
            Request::Discard { id } => {
                self.release(id);
                if let Some(tab) = self.tab(id) {
                    tab.discarded = Some(Instant::now());
                    tab.session.unwatch();
                }
                self.selected = self.selected.filter(|s| *s != id);
            }
            Request::Recover { id } => match self.tab(id) {
                Some(tab) => {
                    tab.discarded = None;
                    self.select = Some(id);
                }
                None => self.problem("It had already ended".into()),
            },
            Request::CopyOutput { id } => self.copy_output(id),
            Request::Search { turn, query } => self.search(turn, query),
            Request::Hide { id } => {
                if let Some(tab) = self.tab(id) {
                    tab.hidden = true;
                }
            }
            Request::Stop { id } => self.stop(id),
            Request::Restart { id } => self.restart(id),
            Request::Rename { id, name } => {
                if let Some(tab) = self.tab(id) {
                    tab.custom_name = Some(name.trim().to_owned()).filter(|n| !n.is_empty());
                }
            }
            Request::Keep { command, on } => self.set_kept(command, on),
            Request::PutCommand { command } => self.put_command(command),
            Request::RemoveCommand { command } => {
                let before = self.saved.needs_login();
                let result = self.saved.remove(command);
                self.report(result);
                self.update_at_login(before);
                self.failures.remove(&command);
                self.set_run(command, None);
                self.tabs.retain(|t| t.saved_id() != Some(command) || !t.ended());
                // Its entry is gone, so a hidden terminal could not be reached.
                for tab in self.tabs.iter_mut().filter(|t| t.saved_id() == Some(command)) {
                    tab.hidden = false;
                }
                self.set_kept(command, false);
            }
            Request::MoveTab { id, before, project } => {
                let project = self.known(project);
                let moved = self.tab(id).is_some_and(|t| std::mem::replace(&mut t.project, project) != project);
                move_before(&mut self.tabs, id, before, |t| t.id);
                if let Some(project) = project.filter(|_| moved) {
                    self.follow_project(id, project);
                }
            }
            Request::MoveCommand { command, before, project } => {
                let result = self.saved.move_command(command, before, self.known(project));
                self.report(result);
                self.refresh_saved();
            }
            Request::PutProject { project, tab } => {
                let (id, result) = self.saved.put_project(project);
                self.report(result);
                if let Some(tab) = tab.and_then(|t| self.tab(t)) {
                    tab.project = Some(id);
                }
            }
            Request::RemoveProject { project } => {
                let result = self.saved.remove_project(project);
                self.report(result);
                for tab in self.tabs.iter_mut().filter(|t| t.project == Some(project)) {
                    tab.project = None;
                }
                self.refresh_saved();
            }
            Request::MoveProject { project, before } => {
                let result = self.saved.move_project(project, before);
                self.report(result);
            }
            Request::CloseUnused { secs } => {
                let result = self.saved.set_close_unused(secs);
                self.report(result);
            }
            Request::Forget { entries } => self.diary.forget(entries),
            Request::DiaryDays { days } => {
                let result = self.saved.set_diary_days(days);
                self.report(result);
                self.diary.keep(days);
                self.store_terminals();
            }
            Request::Reopen { on } => {
                let result = self.saved.set_reopen(on);
                self.report(result);
                if on {
                    self.store_terminals();
                } else if let Err(error) = self.store.forget() {
                    self.problem(format!("Could not delete what was kept: {error}"));
                }
            }
            Request::Update => self.update = !self.update_failed,
            Request::Seen { id } => {
                if let Some(tab) = self.tab(id) {
                    tab.program.seen = true;
                }
            }
            Request::StartProject { project } => {
                for (id, name) in self.together(project) {
                    if let Answer::Problem { text } = self.answer(Ask::Start { command: id }) {
                        self.problem(format!("“{name}”: {text}"));
                    }
                }
            }
            Request::StopProject { project } => {
                for (id, _) in self.together(project) {
                    self.answer(Ask::Stop { command: id });
                }
            }
            Request::Shutdown => {
                // Unlike at logout, the user wants these stopped.
                self.kept.clear();
                self.remember_kept();
                self.finish();
            }
        }
    }

    /// Unlike the window's requests, these do not change what the user is looking at.
    fn answer(&mut self, ask: Ask) -> Answer {
        let problem = |text: String| Answer::Problem { text };
        let command = match ask {
            Ask::Update => return Answer::Already,
            Ask::State => return Answer::State(Box::new(self.state())),
            Ask::Run { folder, project, command } => {
                if !folder.is_dir() {
                    return problem(format!("Folder {} does not exist", folder.display()));
                }
                let select = self.select;
                let id = self.open(folder, None, self.known(project), true);
                self.select = select;
                let Some(id) = id else { return problem("Could not open the terminal".into()) };
                if let Some(tab) = self.tab(id) {
                    tab.command = Some(command.clone());
                }
                self.type_later(id, command, true);
                return Answer::Done;
            }
            Ask::Start { command }
            | Ask::Stop { command }
            | Ask::Restart { command }
            | Ask::Output { command } => command,
        };
        if matches!(ask, Ask::Start { .. } | Ask::Restart { .. })
            && let Some(tab) = self.tabs.iter_mut().find(|t| t.saved_id() == Some(command))
        {
            tab.discarded = None;
        }
        let tab = self.tabs.iter().find(|t| t.saved_id() == Some(command));
        match (ask, tab.map(|t| (t.id, t.status))) {
            (Ask::Output { .. }, Some(_)) => {
                Answer::Output { text: tab.map(|t| t.session.text()).unwrap_or_default() }
            }
            (Ask::Output { .. } | Ask::Stop { .. }, None) => Answer::Already,
            (Ask::Stop { .. }, Some((_, Status::Idle | Status::Failed(_)))) => Answer::Already,
            (Ask::Stop { .. }, Some((id, _))) => {
                self.stop(id);
                Answer::Done
            }
            (Ask::Start { .. }, Some((_, Status::Running))) => Answer::Already,
            (_, Some((id, _))) => {
                self.restart(id);
                Answer::Done
            }
            (_, None) => {
                let saved = self.saved.commands.iter().find(|c| c.id == command).cloned();
                let Some(saved) = saved else { return problem("It was deleted".into()) };
                let folder = expand(&saved.folder);
                if !folder.is_dir() {
                    return problem(format!("Folder {} does not exist", saved.folder));
                }
                let select = self.select;
                self.start(saved, folder, true);
                self.select = select;
                if self.tabs.iter().any(|t| t.saved_id() == Some(command)) {
                    Answer::Done
                } else {
                    problem("Could not open the terminal".into())
                }
            }
        }
    }

    fn copy_output(&self, id: u64) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else { return };
        let output = if tab.running() { tab.session.output() } else { tab.last.clone() };
        let problem = match output {
            Some(output) if output.is_secret() => {
                "The command started with a space, so its output is not kept"
            }
            Some(output) => {
                let (text, cut) = output.text(tab.size);
                return self.reply(&Reply::Output { text, cut });
            }
            None if tab.saved.is_none() && tab.session.hook != Hook::Working => {
                "With this shell Covo cannot tell where an output begins"
            }
            None => "No command has run here yet",
        };
        self.problem(problem.into());
    }

    /// Away from here, as there may be a lot to read and typing must not wait for it.
    fn search(&self, turn: u64, query: String) {
        let Some(client) = self.client.clone() else { return };
        self.searching.store(turn, Ordering::Relaxed);
        let latest = self.searching.clone();
        let tabs = self.tabs.iter().filter(|t| t.discarded.is_none());
        let screens: Vec<_> = tabs.map(|t| (t.id, t.session.shared_screen())).collect();
        thread::spawn(move || {
            let mut tabs = Vec::new();
            if let Some(mut regex) = find::text(&query) {
                for (id, screen) in screens {
                    // The user went on typing.
                    if latest.load(Ordering::Relaxed) != turn {
                        return;
                    }
                    let term = &screen.lock().unwrap().term;
                    let found = find::lines(term, &mut regex);
                    if found.is_empty() {
                        continue;
                    }
                    let lines = found.iter().take(FOUND_LINES).map(|m| {
                        let (text, at) = find::excerpt(term, m);
                        FoundLine { text, from: at.start, to: at.end }
                    });
                    tabs.push(Found { id, count: found.len(), lines: lines.collect() });
                }
            }
            client.push(proto::json(&Reply::Found { turn, tabs }));
        });
    }

    /// Commands that start and stop along with a project: id and name.
    fn together(&self, project: Option<u64>) -> Vec<(u64, String)> {
        let all = self.saved.commands.iter().filter(|c| c.with_project && c.project == project);
        all.map(|c| (c.id, c.name().to_owned())).collect()
    }

    /// Take a terminal to the folder of the project it was moved to, unless it is busy.
    fn follow_project(&mut self, id: u64, project: u64) {
        let Some(folder) = self.saved.projects.iter().find(|p| p.id == project).map(|p| expand(&p.folder)) else {
            return;
        };
        let projects = self.saved.projects.clone();
        let Some(tab) = self.tab(id).filter(|t| t.saved.is_none()) else { return };
        let now = tab.session.cwd().or(tab.folder.clone());
        if now.as_ref().is_some_and(|f| project_of(&projects, f) == Some(project)) {
            return;
        }
        if !folder.is_dir() {
            return self.problem(format!("Moved, but its folder {} does not exist", shorten(&folder)));
        }
        if !tab.used && tab.status == Status::Idle {
            return self.open_again(id, folder);
        }
        let busy = tab.running() || tab.session.foreground().is_some();
        // What was typed may have been deleted.
        let typing = tab.typing && !tab.session.at_empty_prompt() || tab.text.is_some();
        let mode = *tab.session.screen().term.mode();
        let ready = tab.session.hook == Hook::Working && !mode.contains(TermMode::ALT_SCREEN);
        let reason = match change_folder(&folder) {
            Some(text) if ready && !busy && !typing => {
                // Ctrl+E, Ctrl+U: something typed while the last command ran may be there.
                let mut bytes = b"\x05\x15".to_vec();
                // Not as a paste: fish would take the space away.
                bytes.extend(text.into_bytes());
                bytes.push(b'\r');
                tab.moving = true;
                tab.session.write(bytes);
                return;
            }
            _ if busy => " while a command runs",
            _ if typing => ", not to lose what is typed",
            _ => "",
        };
        let now = now.map_or_else(|| "where it was".into(), |f| format!("in {}", shorten(&f)));
        self.problem(format!("Moved. The terminal stays {now}{reason}"));
    }

    /// Nothing was done in it: as if it had been opened there.
    fn open_again(&mut self, id: u64, folder: PathBuf) {
        let Some(size) = self.tab(id).map(|t| t.size) else { return };
        let (session, number) = match self.spawn(id, &folder, None, size, b"") {
            Ok(spawned) => spawned,
            Err(error) => return self.problem(format!("Could not open the terminal: {error}")),
        };
        let client = self.client.clone();
        let Some(tab) = self.tab(id) else { return };
        if let Some(client) = client.filter(|c| tab.session.is_watched_by(c)) {
            session.watch(&client);
        }
        tab.session = session;
        tab.session_number = number;
        tab.started = Instant::now();
        tab.folder = Some(folder);
        tab.typing = false;
        tab.asking = Asking::default();
    }

    /// Write something at the first prompt of a new terminal.
    fn type_later(&mut self, id: u64, text: String, run: bool) {
        let Some(tab) = self.tab(id) else { return };
        tab.text = Some((text, run));
        // From now, or it may count as unused before the shell is ready.
        tab.used = true;
        if tab.session.hook == Hook::None {
            self.after(SHELL_DELAY, Timer::Type { tab: id });
        }
    }

    fn finish(&mut self) {
        self.store_terminals();
        for index in 0..self.tabs.len() {
            self.record(index, None, false);
        }
        self.tabs.iter().for_each(|t| t.session.close());
        // Let them end by themselves before the service manager steps in.
        thread::sleep(Duration::from_millis(200));
        self.quit = true;
    }

    fn report(&self, result: io::Result<()>) {
        if let Err(error) = result {
            self.problem(format!("Could not save: {error}"));
        }
    }

    fn elapsed(&mut self, timer: Timer) {
        match timer {
            Timer::Name { tab, serial } => {
                if let Some(tab) = self.tab(tab)
                    && tab.running()
                    && tab.serial == serial
                {
                    tab.command = tab.current.clone();
                }
            }
            Timer::RunAgain { tab } => {
                if let Some(tab) = self.tab(tab)
                    && let Some(command) = &tab.command
                {
                    let mode = *tab.session.screen().term.mode();
                    // Ctrl+E, Ctrl+U: drop anything half typed.
                    let mut bytes = b"\x05\x15".to_vec();
                    bytes.extend(paste(command, mode));
                    bytes.push(b'\r');
                    tab.session.write(bytes);
                }
            }
            Timer::Retry { tab, session } => {
                if self.tab(tab).is_some_and(|t| t.session_number == session && t.status == Status::Waiting) {
                    self.start_again(tab);
                }
            }
            Timer::Type { tab } => {
                if let Some(tab) = self.tab(tab)
                    && let Some((text, run)) = tab.text.take()
                {
                    let mode = *tab.session.screen().term.mode();
                    // Unless asked to, only the user runs it.
                    let text = if run || mode.contains(TermMode::BRACKETED_PASTE) {
                        text
                    } else {
                        text.replace(['\r', '\n'], " ")
                    };
                    let mut bytes = paste(&text, mode);
                    if run {
                        bytes.push(b'\r');
                    }
                    tab.typing = true;
                    tab.session.write(bytes);
                }
            }
            Timer::Poll => {
                for index in 0..self.tabs.len() {
                    self.poll(index);
                    self.check_asking(index);
                }
                self.close_unused();
                self.close_discarded(DISCARD_LIMIT);
                self.start_scheduled();
                self.update_ports();
                if self.stored.elapsed() >= SAVE_EVERY {
                    self.store_terminals();
                }
                self.after(POLL, Timer::Poll);
            }
        }
    }

    fn note(&mut self, index: usize, note: Note) {
        let dark = self.dark;
        let tab = &mut self.tabs[index];
        match note {
            Note::Shell(report) => {
                tab.session.hook = Hook::Working;
                match report {
                    Report::Start(None) if tab.moving => (),
                    Report::End(_) if tab.moving => {
                        tab.moving = false;
                        tab.typing = false;
                        tab.session.take_output();
                        tab.folder = tab.session.cwd().or(tab.folder.take());
                    }
                    Report::Start(command) => self.started(index, command),
                    Report::End(status) => self.ended(index, status),
                }
            }
            // Answered here, as there may be no window to do it.
            Note::Engine(Event::PtyWrite(text)) => tab.session.write(text),
            Note::Engine(Event::ColorRequest(color, format)) => {
                let color = Palette::new(dark).index(color, tab.session.screen().term.colors());
                tab.session.write(format(color));
            }
            Note::Engine(Event::TextAreaSizeRequest(format)) => {
                let size = {
                    let term = &tab.session.screen().term;
                    WindowSize {
                        num_cols: term.columns() as u16,
                        num_lines: term.screen_lines() as u16,
                        cell_width: 8,
                        cell_height: 16,
                    }
                };
                tab.session.write(format(size));
            }
            Note::Engine(_) => (),
            Note::Status(report) => {
                tab.program.speaks = true;
                tab.program.change(|r| r.apply(report));
                tab.asking.called = None;
                tab.asking.question = None;
                tab.update_blocked();
            }
            Note::Prompt => {
                tab.program.change(Records::end);
                tab.update_blocked();
            }
            Note::Reset => {
                tab.program.change(Records::reset);
                tab.update_blocked();
            }
            Note::Attention(_) if tab.program.speaks => (),
            // Told a little later: a command may also ring because it ended.
            Note::Attention(text) => {
                let key = tab.asking.typed.is_some_and(|at| at.elapsed() < KEY_BELL);
                if tab.running() && (text.is_some() || !key) && tab.asking.called.is_none() {
                    let text = text.unwrap_or_else(|| "It asks for your attention".into());
                    tab.asking.called = Some(text);
                    tab.asking.called_at = Some(Instant::now());
                }
            }
            Note::Exited(status) if tab.saved.is_some() => self.finished(index, status),
            Note::Exited(_) => {
                let id = tab.id;
                self.close(id);
            }
        }
    }

    // ---- Terminals -------------------------------------------------------

    fn spawn(
        &mut self,
        tab: u64,
        folder: &Path,
        command: Option<&str>,
        size: Size,
        before: &[u8],
    ) -> io::Result<(Session, u64)> {
        let number = self.number();
        let tx = self.tx.clone();
        let session = Session::spawn_after(before, &session::user_shell(), tab, folder, command, size, move |note| {
            let _ = tx.send(Message::Note(number, note));
        })?;
        Ok((session, number))
    }

    /// It may have been removed meanwhile.
    fn known(&self, project: Option<u64>) -> Option<u64> {
        project.filter(|p| self.saved.has_project(*p))
    }

    fn open(&mut self, folder: PathBuf, saved: Option<Command>, project: Option<u64>, show: bool) -> Option<u64> {
        self.open_after(b"", folder, saved, project, show)
    }

    /// With something on the screen already.
    fn open_after(
        &mut self,
        before: &[u8],
        folder: PathBuf,
        saved: Option<Command>,
        project: Option<u64>,
        show: bool,
    ) -> Option<u64> {
        let id = self.number();
        // Most likely the window will show it as large as the others.
        let size = self.selected.and_then(|s| self.tab(s)).map(|t| t.size);
        let size = size.unwrap_or(Size { cols: 80, lines: 24 });
        let command = saved.as_ref().map(|s| s.command.clone());
        let (session, session_number) = match self.spawn(id, &folder, command.as_deref(), size, before) {
            Ok(spawned) => spawned,
            Err(error) => {
                self.problem(format!("Could not open the terminal: {error}"));
                return None;
            }
        };
        let draft = command.clone().map(|c| self.draft(c, Some(folder.clone())));
        self.tabs.push(Tab {
            id,
            session,
            session_number,
            size,
            status: if saved.is_some() { Status::Running } else { Status::Idle },
            serial: 0,
            command,
            current: None,
            custom_name: None,
            stops: 0,
            restarting: false,
            saved,
            started: Instant::now(),
            used: false,
            folder: Some(folder),
            hidden: !show,
            project,
            asking: Asking::default(),
            program: Program::default(),
            draft,
            text: None,
            typing: false,
            moving: false,
            ports: Vec::new(),
            secret: false,
            reopened: None,
            discarded: None,
            last: None,
        });
        if show {
            self.select = Some(id);
        }
        Some(id)
    }

    fn draft(&mut self, command: String, folder: Option<PathBuf>) -> Draft {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        // Two may start together.
        self.last_entry = (now.as_micros() as u64).max(self.last_entry + 1);
        Draft { id: self.last_entry, started: Instant::now(), command, folder }
    }

    /// Put the command of this terminal in the diary, now that it ended.
    fn record(&mut self, index: usize, status: Option<i32>, stopped: bool) {
        let tab = &mut self.tabs[index];
        let output = tab.session.take_output();
        tab.last = output.clone();
        // Missing when the user hid the command from the shell's history.
        let (Some(draft), Some(output)) = (tab.draft.take(), output) else { return };
        if self.saved.diary_days == 0 {
            return;
        }
        let entry = Entry {
            id: draft.id,
            command: draft.command,
            name: tab.saved.as_ref().map(|s| s.name().to_owned()),
            saved: tab.saved_id(),
            folder: draft.folder.as_deref().map(shorten).unwrap_or_default(),
            project: tab.saved.as_ref().map_or(tab.project, |s| s.project),
            millis: draft.started.elapsed().as_millis() as u64,
            status,
            stopped,
            ..Default::default()
        };
        self.diary.add(entry, output, tab.size);
    }

    fn close(&mut self, id: u64) {
        if let Some(index) = self.tabs.iter().position(|t| t.id == id) {
            self.record(index, None, false);
        }
        self.tabs.retain(|t| t.id != id);
        if self.selected == Some(id) {
            self.selected = None;
        }
    }

    /// Those the user closed at least this long ago. The window does it earlier.
    fn close_discarded(&mut self, limit: Duration) {
        let over = |t: &&Tab| t.discarded.is_some_and(|at| at.elapsed() >= limit);
        let ids: Vec<_> = self.tabs.iter().filter(over).map(|t| t.id).collect();
        for id in ids {
            self.close(id);
        }
    }

    /// Terminals opened and then forgotten. Even half a command counts as use, and so does
    /// giving the terminal a name.
    fn close_unused(&mut self) {
        let limit = Duration::from_secs(self.saved.close_unused_secs.into());
        if limit.is_zero() {
            return;
        }
        let unused = |t: &&Tab| {
            !t.used && t.saved.is_none() && t.custom_name.is_none() && t.started.elapsed() >= limit
        };
        let ids: Vec<_> = self.tabs.iter().filter(unused).map(|t| t.id).collect();
        for id in ids {
            self.close(id);
        }
    }

    fn started(&mut self, index: usize, command: Option<String>) {
        let tab = &self.tabs[index];
        // Without the hook there is no telling its output from the rest.
        let recorded = command.clone().filter(|_| tab.session.hook == Hook::Working);
        // The command may be changing it right now.
        let folder = tab.folder.clone();
        let draft = recorded.map(|c| self.draft(c, folder));
        let tab = &mut self.tabs[index];
        tab.draft = draft;
        tab.secret |= command.is_none();
        tab.reopened = None;
        tab.moving = false;
        tab.serial += 1;
        tab.used = true;
        tab.stops = 0;
        tab.current = command;
        tab.status = Status::Running;
        tab.asking = Asking::default();
        tab.program = Program::default();
        let timer = Timer::Name { tab: tab.id, serial: tab.serial };
        self.after(NAMING_DELAY, timer);
    }

    fn ended(&mut self, index: usize, status: i32) {
        let tab = &mut self.tabs[index];
        let id = tab.id;
        tab.typing = false;
        tab.folder = tab.session.cwd().or(tab.folder.take());
        tab.program.change(Records::end);
        tab.update_blocked();
        // The prompt also comes back after an empty line.
        if !tab.running() {
            if tab.text.is_some() {
                self.after(PROMPT_DELAY, Timer::Type { tab: id });
            }
            return;
        }
        // 130 is Ctrl+C.
        let wanted = tab.stops > 0 || tab.restarting || status == 130;
        let failed = status != 0 && !wanted;
        self.record(index, Some(status), wanted);
        let tab = &mut self.tabs[index];
        tab.status = if failed { Status::Failed(status) } else { Status::Idle };
        tab.stops = 0;
        if failed {
            // Its failure says enough.
            tab.program.change(Records::reset);
        }
        if failed && tab.current.is_some() {
            tab.command = tab.current.clone();
        }
        if std::mem::take(&mut tab.restarting) {
            self.after(PROMPT_DELAY, Timer::RunAgain { tab: id });
        } else if failed && tab.discarded.is_none() {
            let title = format!("“{}” failed", tab.name());
            let port = self.busy_port(index);
            let reason = port.unwrap_or_else(|| format!("Exit code {status}"));
            self.notice(title, reason, Some(id));
        }
    }

    fn update_ports(&mut self) {
        if self.ports.update(self.tabs.iter().map(|t| t.session.root()).collect()) {
            for tab in &mut self.tabs {
                tab.ports = self.ports.of(tab.session.root());
            }
        }
    }

    /// Who has the port that the command of this terminal wanted, if it failed for that.
    fn busy_port(&self, index: usize) -> Option<String> {
        let tab = &self.tabs[index];
        let output = tab.session.tail(40);
        let (output, command) = match &tab.saved {
            Some(saved) => (output.as_str(), saved.command.as_str()),
            None => {
                // What earlier commands printed is not about this one.
                let command = tab.current.as_deref()?;
                let first = command.lines().next().filter(|l| !l.is_empty())?;
                (&output[output.rfind(first)? + first.len()..], command)
            }
        };
        let port = ports::busy(output, command)?;
        let roots: Vec<_> = self.tabs.iter().map(|t| t.session.root()).collect();
        let who = match ports::holder(port, &roots) {
            Holder::Terminal(root) if root == tab.session.root() => {
                "a program started in the same terminal".to_owned()
            }
            Holder::Terminal(root) => {
                let other = self.tabs.iter().find(|t| t.session.root() == root)?;
                let project = other.saved.as_ref().map_or(other.project, |s| s.project);
                let project = self.saved.projects.iter().find(|p| Some(p.id) == project);
                let place = project.map(|p| format!(", in {}", p.name)).unwrap_or_default();
                format!("“{}”{place}", other.name())
            }
            Holder::Program(name) => format!("{name}, outside Covo"),
            Holder::Unknown => "a program of the system or of another user".to_owned(),
        };
        Some(format!("Port {port} is already used by {who}"))
    }

    /// Shells without the hook: we only know whether something is running.
    fn poll(&mut self, index: usize) {
        let tab = &self.tabs[index];
        if tab.saved.is_some() {
            return;
        }
        match tab.session.hook {
            Hook::None => (),
            // What runs meanwhile are the user's own files, not commands.
            Hook::Expected(since) if since.elapsed() >= HOOK_LIMIT => {
                let (id, text) = (tab.id, tab.text.is_some());
                self.tabs[index].session.hook = Hook::None;
                if text {
                    self.after(Duration::ZERO, Timer::Type { tab: id });
                }
                return;
            }
            Hook::Expected(_) | Hook::Working => return,
        }
        match (tab.session.foreground(), tab.running()) {
            (Some(pgrp), false) => {
                let command = std::fs::read(format!("/proc/{pgrp}/cmdline"))
                    .map(|c| String::from_utf8_lossy(&c).replace('\0', " ").trim().to_owned());
                self.started(index, command.ok().filter(|c| !c.is_empty()));
            }
            (None, true) => self.ended(index, 0),
            _ => (),
        }
    }

    /// Look at a running command that went quiet. While nothing happens this costs nothing.
    fn check_asking(&mut self, index: usize) {
        let tab = &mut self.tabs[index];
        if tab.discarded.is_some() {
            return;
        }
        if tab.running() && !tab.program.speaks {
            tab.look_for_question();
        }
        let (asking, program) = (&mut tab.asking, &mut tab.program);
        let recent = |at: Option<Instant>, limit| at.is_some_and(|at| at.elapsed() < limit);
        if recent(asking.called_at, CALL_DELAY)
            || recent(program.changed, CALL_DELAY)
            || recent(program.notified, STATUS_PAUSE)
        {
            return;
        }
        let news = if tab.status == Status::Running { asking.news() } else { None };
        let (what, text) = if let Some(text) = news {
            ("is waiting for you", text)
        } else if let Some(outcome) = program.outcome().filter(|_| !program.told) {
            program.told = true;
            match outcome.failed {
                true => ("had a problem", outcome.text.unwrap_or_else(|| "It stopped with an error".into())),
                false => ("has finished", outcome.text.unwrap_or_else(|| "It is ready for you".into())),
            }
        } else {
            return;
        };
        if program.speaks {
            program.notified = Some(Instant::now());
        }
        let (title, id) = (format!("“{}” {what}", tab.name()), tab.id);
        self.notice(title, text, Some(id));
    }

    /// The user wants it stopped, so keep alive must not bring it back.
    fn stop(&mut self, id: u64) {
        self.release(id);
        let Some(tab) = self.tab(id) else { return };
        tab.restarting = false;
        if tab.status == Status::Waiting {
            self.end_waiting(id);
        } else {
            tab.interrupt();
        }
    }

    fn restart(&mut self, id: u64) {
        let Some(tab) = self.tab(id) else { return };
        match tab.status {
            _ if tab.ended() => self.run_again(id),
            Status::Waiting => self.start_again(id),
            Status::Running => {
                // Pressed again because the command ignores the signal: insist.
                tab.restarting = true;
                tab.interrupt();
            }
            _ => self.after(Duration::ZERO, Timer::RunAgain { tab: id }),
        }
    }

    // ---- Saved commands --------------------------------------------------

    /// Start a saved command, or go to it when it is already running or its output is open.
    fn launch(&mut self, id: u64) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.saved_id() == Some(id)) {
            tab.hidden = false;
            let closed = tab.discarded.take().is_some();
            let (tab, again) = (tab.id, closed && tab.ended());
            self.select = Some(tab);
            if again {
                self.run_again(tab);
            }
            return;
        }
        let Some(command) = self.saved.commands.iter().find(|c| c.id == id).cloned() else {
            return;
        };
        let Some(folder) = self.folder_of(&command) else { return };
        self.start(command, folder, true);
    }

    fn start(&mut self, command: Command, folder: PathBuf, show: bool) {
        let id = command.id;
        self.failures.remove(&id);
        self.retries.remove(&id);
        if command.keep_alive {
            self.kept.insert(id);
        }
        self.open(folder, Some(command), None, show);
    }

    fn launch_at_login(&mut self) {
        let ids: Vec<_> =
            self.saved.commands.iter().filter(|c| c.at_login).map(|c| c.id).collect();
        for id in ids {
            self.launch(id);
        }
    }

    /// The commands kept alive that were on when the previous daemon ended, unless the user
    /// stopped everything.
    fn launch_kept(&mut self) {
        let select = self.select;
        for Kept { command: id, hidden } in self.lasting.list().to_vec() {
            let wanted = self.saved.commands.iter().any(|c| c.id == id && c.keep_alive);
            if wanted && !self.tabs.iter().any(|t| t.saved_id() == Some(id)) {
                self.start_unasked(id, !hidden);
            }
        }
        self.select = select;
    }

    fn remember_kept(&mut self) {
        let on = self.tabs.iter().filter_map(|t| {
            let command = t.saved_id().filter(|id| !t.ended() && self.kept.contains(id))?;
            Some(Kept { command, hidden: t.hidden })
        });
        if let Err(error) = self.lasting.set(on.collect()) {
            eprintln!("could not remember the commands kept alive: {error}");
        }
    }

    /// Commands with a schedule, and when each is due.
    fn scheduled(&self) -> impl Iterator<Item = (u64, Option<i64>)> {
        self.saved.commands.iter().filter(|c| !c.keep_alive).filter_map(|c| {
            let schedule = c.schedule.as_ref()?;
            Some((c.id, self.runs.get(c.id).and_then(|last| schedule.next(last))))
        })
    }

    fn set_run(&mut self, command: u64, at: Option<i64>) {
        if let Err(error) = self.runs.set(command, at) {
            eprintln!("could not remember when commands ran: {error}");
        }
    }

    /// Uses the time of the day, as timers stand still while the computer sleeps. What was
    /// missed meanwhile runs once.
    fn start_scheduled(&mut self) {
        let now = schedule::now();
        if now - self.checked > ASLEEP {
            self.settled = now + SETTLE;
        }
        self.checked = now;
        self.settled = self.settled.min(now + SETTLE);
        for (id, next) in self.scheduled().collect::<Vec<_>>() {
            match self.runs.get(id) {
                Some(last) if last <= now => (),
                // New, or the clock went back: do not wait for the old time to come again.
                _ => {
                    self.set_run(id, Some(now));
                    continue;
                }
            }
            if now < self.settled || next.is_none_or(|at| at > now) {
                continue;
            }
            self.set_run(id, Some(now));
            match self.tabs.iter().find(|t| t.saved_id() == Some(id)) {
                Some(tab) if tab.ended() => {
                    let tab = tab.id;
                    self.run_again(tab);
                    continue;
                }
                // Still busy with the previous time.
                Some(_) => continue,
                None => (),
            }
            self.start_unasked(id, false);
        }
    }

    /// Start a saved command that the user did not ask for just now.
    fn start_unasked(&mut self, id: u64, show: bool) {
        let Some(command) = self.saved.commands.iter().find(|c| c.id == id).cloned() else {
            return;
        };
        let folder = expand(&command.folder);
        if folder.is_dir() {
            self.start(command, folder, show);
        } else {
            let reason = format!("Folder {} does not exist", command.folder);
            self.notice(format!("“{}” failed", command.name()), reason.clone(), None);
            self.failures.insert(id, reason);
        }
    }

    /// The service only needs to start at login while some command does.
    fn update_at_login(&self, before: bool) {
        let now = self.saved.needs_login();
        if now != before {
            let _ = self.at_login.send(now);
        }
    }

    fn folder_of(&self, command: &Command) -> Option<PathBuf> {
        let folder = expand(&command.folder);
        if folder.is_dir() {
            return Some(folder);
        }
        self.problem(format!("“{}”: folder {} does not exist", command.name(), command.folder));
        None
    }

    /// Stop bringing the command of this terminal back.
    fn release(&mut self, id: u64) {
        if let Some(saved) = self.tab(id).and_then(|t| t.saved_id()) {
            self.kept.remove(&saved);
        }
    }

    /// Pause or resume keep alive, leaving a running command alone.
    fn set_kept(&mut self, command: u64, keep: bool) {
        let tab = self.tabs.iter().find(|t| t.saved_id() == Some(command) && !t.ended());
        let tab = tab.map(|t| (t.id, t.status));
        if keep {
            if tab.is_some() {
                self.kept.insert(command);
            }
            return;
        }
        self.kept.remove(&command);
        if let Some((id, Status::Waiting)) = tab {
            self.end_waiting(id);
        }
    }

    fn put_command(&mut self, command: Command) {
        let id = command.id;
        let old = self.saved.commands.iter().find(|c| c.id == id);
        let before = old.map(|c| c.keep_alive);
        let rescheduled = old.is_some_and(|c| c.schedule != command.schedule);
        let keep = command.keep_alive;
        let at_login = self.saved.needs_login();
        let result = self.saved.put(command);
        self.report(result);
        self.update_at_login(at_login);
        if rescheduled {
            // Counted from now, so that it does not start right away.
            self.set_run(id, None);
        }
        // Only a change of the switch matters: a paused command stays paused.
        if before.is_some_and(|b| b != keep) {
            self.set_kept(id, keep);
        }
        self.refresh_saved();
    }

    /// Terminals keep a copy of their command, even once it is deleted.
    fn refresh_saved(&mut self) {
        for tab in &mut self.tabs {
            let Some(saved) = &mut tab.saved else { continue };
            match self.saved.commands.iter().find(|c| c.id == saved.id) {
                Some(new) => saved.clone_from(new),
                None => saved.project = saved.project.filter(|p| self.saved.has_project(*p)),
            }
        }
    }

    /// The user wants to see the output before the terminal goes. Unless they never saw the
    /// terminal, or closed it: the output is in the history.
    fn leave_open(&mut self, id: u64, status: Status, how: &str) {
        let Some(tab) = self.tab(id) else { return };
        if tab.hidden || tab.discarded.is_some() {
            return self.close(id);
        }
        tab.status = status;
        tab.restarting = false;
        // When it ended, from now on.
        tab.started = Instant::now();
        // Closing it can be undone.
        tab.used = true;
        tab.asking = Asking::default();
        tab.program = Program::default();
        tab.ports.clear();
        let color = if matches!(status, Status::Failed(_)) { "\x1b[31m" } else { "\x1b[2m" };
        tab.session.print_end(&format!(
            "{color}── {how}\x1b[0m\x1b[2m · Enter to run again, Ctrl+W to close ──"
        ));
    }

    /// It was about to start again, and now it must not.
    fn end_waiting(&mut self, id: u64) {
        let Some(tab) = self.tab(id) else { return };
        tab.stops = 1;
        let status = match tab.session.exit_code() {
            Some(code) if code != 0 && code != 130 => Status::Failed(code),
            _ => Status::Idle,
        };
        self.leave_open(id, status, "Stopped");
    }

    /// Run a command that ended again, where its output is.
    fn run_again(&mut self, id: u64) {
        let Some(command) = self.tab(id).and_then(|t| t.saved.clone()) else { return };
        // Better to keep the output than nothing.
        if self.folder_of(&command).is_none() {
            return;
        }
        self.failures.remove(&command.id);
        self.retries.remove(&command.id);
        if command.keep_alive {
            self.kept.insert(command.id);
        }
        self.start_again(id);
    }

    /// Run the command of an ended terminal again, in its place.
    fn start_again(&mut self, id: u64) {
        let Some(tab) = self.tab(id) else { return };
        let (Some(command), size) = (tab.saved.clone(), tab.size) else { return };
        let spawned = self.folder_of(&command).and_then(|folder| {
            self.spawn(id, &folder, Some(&command.command), size, b"")
                .map_err(|e| self.problem(format!("“{}”: {e}", command.name())))
                .ok()
        });
        let client = self.client.clone();
        let draft = self.draft(command.command.clone(), Some(expand(&command.folder)));
        let Some(tab) = self.tab(id) else { return };
        let Some((session, number)) = spawned else {
            self.release(id);
            self.close(id);
            return;
        };
        if let Some(client) = client.filter(|c| tab.session.is_watched_by(c)) {
            session.watch(&client);
        }
        tab.session = session;
        tab.session_number = number;
        tab.command = Some(command.command);
        tab.status = Status::Running;
        tab.stops = 0;
        tab.restarting = false;
        tab.started = Instant::now();
        tab.asking = Asking::default();
        tab.program = Program::default();
        tab.draft = Some(draft);
        tab.ports.clear();
    }

    /// The command of a one-command terminal ended: so does the terminal.
    fn finished(&mut self, index: usize, status: i32) {
        let tab = &mut self.tabs[index];
        let (id, session) = (tab.id, tab.session_number);
        let Some(command) = tab.saved.clone() else { return };
        let wanted = tab.stops > 0 || tab.restarting || status == 130;
        let steady = tab.started.elapsed() >= STEADY;
        // One that keeps failing would fill the diary with the same lines.
        let again = self.kept.contains(&command.id) && !steady;
        let failures = self.retries.get(&command.id).copied().unwrap_or(0);
        if !again || failures < NOTIFY_AFTER {
            self.record(index, Some(status), wanted);
        } else {
            self.tabs[index].draft = None;
        }
        let tab = &mut self.tabs[index];
        if tab.restarting {
            self.start_again(id);
            return;
        }
        // Closed by the user: how it ends is no news.
        let wanted = wanted || tab.discarded.is_some();
        let took = duration(tab.started.elapsed());
        let tail = tab.session.tail(3);
        // It will still be there, unless it is out of sight.
        let shown = Some(id).filter(|_| !tab.hidden && tab.discarded.is_none());
        let kept = self.kept.contains(&command.id);
        if kept && steady {
            self.retries.remove(&command.id);
        }
        let retries = self.retries.get(&command.id).copied().unwrap_or(0);

        if status != 0 && !wanted {
            let reason =
                if tail.is_empty() { format!("Exit code {status}") } else { tail };
            let reason = match self.busy_port(index) {
                Some(port) => format!("{port}\n{reason}"),
                None => reason,
            };
            if !kept {
                self.notice(format!("“{}” failed", command.name()), reason.clone(), shown);
            } else if retries + 1 == NOTIFY_AFTER {
                // Bringing it back is routine: only tell when it does not help.
                let title = format!("“{}” keeps stopping", command.name());
                self.notice(title, reason.clone(), None);
            }
            self.failures.insert(command.id, reason);
        } else {
            if command.notify && !wanted && !kept {
                self.notice(format!("“{}” finished", command.name()), format!("Took {took}"), shown);
            }
            self.failures.remove(&command.id);
        }
        if !kept {
            let (status, how) = match status {
                _ if wanted => (Status::Idle, format!("Stopped after {took}")),
                0 => (Status::Idle, format!("Finished in {took}")),
                _ => (Status::Failed(status), format!("Failed with code {status} after {took}")),
            };
            self.tabs[index].stops = u32::from(wanted);
            self.leave_open(id, status, &how);
            return;
        }

        // Keep the output in view meanwhile.
        self.tabs[index].status = Status::Waiting;
        self.retries.insert(command.id, retries + 1);
        let delay = (1 << retries.min(5)).min(MAX_RETRY_SECS);
        self.after(Duration::from_secs(delay), Timer::Retry { tab: id, session });
    }

    /// The window knows whether the user is looking. Without one, tell the desktop.
    fn notice(&self, title: String, body: String, tab: Option<u64>) {
        if self.client.is_some() {
            self.reply(&Reply::Notice { title, body, tab });
        } else {
            notify_desktop(&title, &body);
        }
    }
}

/// What to type to go to a folder, in any shell. With a space in front, to stay out of the
/// history.
fn change_folder(folder: &Path) -> Option<String> {
    let path = folder.to_str()?;
    // Shells do not agree on how to write these.
    if path.contains(|c: char| c.is_control() || c == '\\') {
        return None;
    }
    let plain = |text: &str| text.chars().all(|c| c.is_alphanumeric() || "/._-+,@".contains(c));
    let short = shorten(folder);
    Some(if plain(short.strip_prefix('~').unwrap_or(&short)) {
        format!(" cd {short}")
    } else {
        format!(" cd '{}'", path.replace('\'', r"'\''"))
    })
}

/// The two largest units are enough.
pub fn duration(time: Duration) -> String {
    let secs = time.as_secs();
    match (secs / 3600, secs / 60 % 60, secs % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, m, s) => format!("{m} min {s} s"),
        (h, m, _) => format!("{h} h {m} min"),
    }
}

fn start_at_login(on: bool) -> io::Result<()> {
    let systemctl = |action: &str| {
        Process::new("systemctl").args(["--user", action, "covo.service"]).output()
    };
    // Changing it makes systemd reload everything: avoid it when there is no need.
    if systemctl("is-enabled")?.status.success() == on {
        return Ok(());
    }
    let output = systemctl(if on { "enable" } else { "disable" })?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_owned()))
}

fn notify_desktop(title: &str, body: &str) {
    let quote = |text: &str| {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n"))
    };
    // The body may have markup.
    let body = body.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let child = Process::new("gdbus")
        .args(["call", "--session", "--dest", "org.freedesktop.Notifications"])
        .args(["--object-path", "/org/freedesktop/Notifications"])
        .args(["--method", "org.freedesktop.Notifications.Notify", "Covo", "0", crate::APP_ID])
        .args([&quote(title), &quote(&body), "[]"])
        .args([&format!("{{\"desktop-entry\": <\"{}\">}}", crate::APP_ID), "--", "-1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn();
    if let Ok(mut child) = child {
        thread::spawn(move || child.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_folder() {
        let text = |path: &str| change_folder(Path::new(path));
        assert_eq!(text("/srv/my-api_2").unwrap(), " cd /srv/my-api_2");
        assert_eq!(text("/srv/my api").unwrap(), " cd '/srv/my api'");
        assert_eq!(text("/srv/it's $HOME").unwrap(), r" cd '/srv/it'\''s $HOME'");
        assert_eq!(text("/srv/~x").unwrap(), " cd '/srv/~x'");
        assert_eq!(change_folder(&crate::saved::home().join("dev")).unwrap(), " cd ~/dev");
        assert_eq!(change_folder(&crate::saved::home()).unwrap(), " cd ~");
        assert!(text("/srv/a\nb").is_none() && text(r"/srv/a\b").is_none());
    }

    #[test]
    fn durations() {
        let text = |secs| duration(Duration::from_secs(secs));
        assert_eq!(text(0), "0 s");
        assert_eq!(text(59), "59 s");
        assert_eq!(text(723), "12 min 3 s");
        assert_eq!(text(7384), "2 h 3 min");
    }
}

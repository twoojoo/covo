//! Messages between the daemon and the window, over a Unix socket.
//!
//! A frame is a length (4 bytes), a kind (1 byte) and a payload. Terminal data
//! travels raw, everything else is JSON.

use std::io::{self, Read};
use std::path::PathBuf;

use alacritty_terminal::grid::Dimensions;
use serde::{Deserialize, Serialize};

use crate::saved::{Command, Project};
use crate::status::Outcome;

/// Raise when old and new cannot work together. The daemon keeps running across
/// updates, so they do meet: prefer adding optional fields.
pub const PROTOCOL: u32 = 1;
/// Raise when adding requests or settings: older daemons ignore the ones they do not know.
/// 4 added `Command::notify`, 5 `TabInfo::asking`,
/// 6 `Command::schedule`, 7 `Schedule::Cron`, 8 the diary, 9 `TabInfo::outcome`,
/// 10 `Command::with_project` and `TabInfo::ports`, 11 updating in place and `State::reopen`,
/// 12 undoing a close and copying the last output, 13 looking in every terminal.
pub const REVISION: u32 = 13;
const MAX_FRAME: usize = 256 << 20;

pub const JSON: u8 = b'J';
/// Daemon to window: terminal id (8 bytes), output.
pub const OUTPUT: u8 = b'O';
/// Daemon to window: terminal id (8), columns (2), lines (2), what to draw from scratch.
pub const SCREEN: u8 = b'S';
/// Window to daemon: terminal id (8 bytes), typed bytes.
pub const INPUT: u8 = b'I';

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Status {
    Idle,
    Running,
    Failed(i32),
    /// A kept-alive command stopped and is about to start again.
    Waiting,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TabInfo {
    pub id: u64,
    pub name: String,
    pub custom_name: Option<String>,
    pub status: Status,
    pub folder: Option<PathBuf>,
    /// What restart runs.
    pub command: Option<String>,
    pub can_restart: bool,
    /// The saved command it exists for, if any.
    pub saved: Option<u64>,
    /// How many times stop was pressed for the running command.
    pub stops: u32,
    /// Closed by the user while its kept-alive command goes on.
    pub hidden: bool,
    #[serde(default)]
    pub project: Option<u64>,
    /// The running command waits for the user, with what it asks.
    #[serde(default)]
    pub asking: Option<String>,
    /// How its program ended what it was doing, until the user sees it.
    #[serde(default)]
    pub outcome: Option<Outcome>,
    /// Those its programs listen on, lowest first.
    #[serde(default)]
    pub ports: Vec<u16>,
    /// Its first process. Zero from daemons before revision 10.
    #[serde(default)]
    pub root: i32,
    /// Whether anything was ever typed in it. Since revision 12.
    #[serde(default)]
    pub used: bool,
}

/// Everything the window shows besides the terminals' contents.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub tabs: Vec<TabInfo>,
    pub selected: Option<u64>,
    pub commands: Vec<Command>,
    #[serde(default)]
    pub projects: Vec<Project>,
    /// Only from daemons before revision 3, which had these instead of projects.
    #[serde(default)]
    pub folders: Vec<String>,
    /// Saved commands that start again when they stop.
    pub kept: Vec<u64>,
    /// Saved commands whose last run failed, with the reason.
    pub failures: Vec<(u64, String)>,
    /// Seconds before closing a terminal nobody typed in; zero is never.
    #[serde(default)]
    pub close_unused_secs: u32,
    /// When scheduled commands start next, in seconds since 1970.
    #[serde(default)]
    pub next: Vec<(u64, i64)>,
    /// How long the diary lasts; zero is off.
    #[serde(default)]
    pub diary_days: u32,
    /// Goes up when the diary changes.
    #[serde(default)]
    pub diary: u64,
    /// Open the same terminals again after a logout.
    #[serde(default)]
    pub reopen: bool,
}

impl State {
    /// Why the last run of a saved command failed, if it did.
    pub fn failure(&self, command: u64) -> Option<&str> {
        self.failures.iter().find(|f| f.0 == command).map(|f| f.1.as_str())
    }
}

impl TabInfo {
    /// Its saved command ended, and it stays open only to show the output.
    pub fn ended(&self) -> bool {
        self.saved.is_some() && matches!(self.status, Status::Idle | Status::Failed(_))
    }
}

impl State {
    /// Those that start and stop along with a project, and whether each is running.
    pub fn together(&self, project: Option<u64>) -> impl Iterator<Item = (&Command, bool)> {
        let commands = self.commands.iter().filter(move |c| c.with_project && c.project == project);
        commands.map(|c| (c, self.tabs.iter().any(|t| t.saved == Some(c.id) && !t.ended())))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// Send this terminal's contents from now on; it is also the one in front.
    Watch { id: u64 },
    Resize { id: u64, cols: u16, lines: u16, width: u16, height: u16 },
    Theme { dark: bool },
    Open {
        folder: Option<PathBuf>,
        #[serde(default)]
        project: Option<u64>,
        /// Written at the prompt, for the user to run. Since revision 8.
        #[serde(default)]
        text: Option<String>,
    },
    Launch { command: u64 },
    Close { id: u64 },
    /// Close, but not right away: it goes on out of sight until `Close`, or until the window
    /// leaves. Since revision 12, as the two after it.
    Discard { id: u64 },
    /// Undo that.
    Recover { id: u64 },
    /// What the last command printed, or the running one so far.
    CopyOutput { id: u64 },
    /// Look for a text in every terminal. `turn` comes back with the answer. Since revision 13.
    Search { turn: u64, query: String },
    Hide { id: u64 },
    Stop { id: u64 },
    Restart { id: u64 },
    Rename { id: u64, name: String },
    Keep { command: u64, on: bool },
    PutCommand { command: Command },
    RemoveCommand { command: u64 },
    /// Without `before`, to the end. Since revision 1.
    MoveTab {
        id: u64,
        before: Option<u64>,
        #[serde(default)]
        project: Option<u64>,
    },
    MoveCommand {
        command: u64,
        before: Option<u64>,
        #[serde(default)]
        project: Option<u64>,
    },
    /// Zero is never. Since revision 2.
    CloseUnused { secs: u32 },
    /// Add or change a project, moving a terminal into it. Since revision 3, as those below.
    PutProject { project: Project, tab: Option<u64> },
    RemoveProject { project: u64 },
    MoveProject { project: u64, before: Option<u64> },
    /// Delete from the diary. Since revision 8, as the next one.
    Forget { entries: Vec<u64> },
    /// Zero turns the diary off and empties it.
    DiaryDays { days: u32 },
    /// The user is looking at this terminal. Since revision 9.
    Seen { id: u64 },
    /// The commands that go with the project, or with none. Since revision 10.
    StartProject { project: Option<u64> },
    StopProject { project: Option<u64> },
    Reopen { on: bool },
    /// If another version was installed, become that one. Since revision 11, as the one above.
    Update,
    /// End every terminal and the daemon. Must keep working across protocols.
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    /// Always the first message.
    Hello {
        protocol: u32,
        #[serde(default)]
        revision: u32,
    },
    State(State),
    /// The user asked for this terminal: show it.
    Select { id: u64 },
    Resized { id: u64, cols: u16, lines: u16 },
    /// Something failed. With `tab`, it is about the command typed in there.
    Notice { title: String, body: String, tab: Option<u64> },
    /// What `CopyOutput` asked for. With `cut`, the beginning is missing.
    Output { text: String, cut: bool },
    /// The terminals that have what `Search` asked for.
    Found { turn: u64, tabs: Vec<Found> },
    /// About to become another version: connect again.
    Updating,
    /// A request could not be carried out.
    Problem { text: String },
}

/// Where a terminal has the text looked for.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Found {
    pub id: u64,
    /// Lines that have it.
    pub count: usize,
    /// The newest of them, last printed first.
    pub lines: Vec<FoundLine>,
}

/// A line, and the bytes of it that match.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FoundLine {
    pub text: String,
    pub from: usize,
    pub to: usize,
}

/// Size of a terminal, for the engine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub cols: usize,
    pub lines: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.lines
    }
    fn screen_lines(&self) -> usize {
        self.lines
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| format!("/run/user/{}", unsafe { libc::getuid() }).into())
        .join("covo")
}

pub fn socket_path() -> PathBuf {
    runtime_dir().join("daemon.sock")
}

pub fn frame(kind: u8, parts: &[&[u8]]) -> Vec<u8> {
    let length: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = Vec::with_capacity(length + 5);
    out.extend((length as u32 + 1).to_le_bytes());
    out.push(kind);
    parts.iter().for_each(|p| out.extend(*p));
    out
}

pub fn json(message: &impl Serialize) -> Vec<u8> {
    frame(JSON, &[&serde_json::to_vec(message).expect("messages are plain data")])
}

/// Split the id from the start of a payload.
pub fn take_id(payload: &[u8]) -> Option<(u64, &[u8])> {
    let (id, rest) = payload.split_first_chunk()?;
    Some((u64::from_le_bytes(*id), rest))
}

pub fn take_u16(payload: &[u8]) -> Option<(u16, &[u8])> {
    let (value, rest) = payload.split_first_chunk()?;
    Some((u16::from_le_bytes(*value), rest))
}

/// Reads frames from a stream. A read that times out loses nothing.
pub struct FrameReader<R> {
    stream: R,
    buffer: Vec<u8>,
    start: usize,
}

impl<R: Read> FrameReader<R> {
    pub fn new(stream: R) -> Self {
        Self { stream, buffer: Vec::new(), start: 0 }
    }

    pub fn stream(&self) -> &R {
        &self.stream
    }

    /// Next frame as kind and payload.
    pub fn read(&mut self) -> io::Result<(u8, &[u8])> {
        let length = loop {
            let ready = &self.buffer[self.start..];
            if let Some((length, rest)) = ready.split_first_chunk() {
                let length = u32::from_le_bytes(*length) as usize;
                if length == 0 || length > MAX_FRAME {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                if rest.len() >= length {
                    break length;
                }
            }
            self.buffer.drain(..self.start);
            self.start = 0;
            let mut chunk = [0; 65536];
            match self.stream.read(&mut chunk)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => self.buffer.extend_from_slice(&chunk[..n]),
            }
        };
        let body = self.start + 4;
        self.start = body + length;
        Ok((self.buffer[body], &self.buffer[body + 1..body + length]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives one byte at a time, with a timeout before each.
    struct Slow(Vec<u8>, bool);
    impl Read for Slow {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            self.1 = !self.1;
            if self.1 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            if self.0.is_empty() {
                return Ok(0);
            }
            out[0] = self.0.remove(0);
            Ok(1)
        }
    }

    #[test]
    fn frames_survive_slow_streams() {
        let mut bytes = frame(OUTPUT, &[&7u64.to_le_bytes(), b"ciao"]);
        bytes.extend(json(&Request::Close { id: 3 }));
        let mut reader = FrameReader::new(Slow(bytes, false));
        let mut frames = Vec::new();
        loop {
            match reader.read() {
                Ok((kind, payload)) => frames.push((kind, payload.to_vec())),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(_) => break,
            }
        }
        assert_eq!(frames.len(), 2);
        assert_eq!(take_id(&frames[0].1), Some((7, &b"ciao"[..])));
        assert_eq!(frames[1].1, br#"{"Close":{"id":3}}"#);
    }
}

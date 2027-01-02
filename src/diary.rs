//! What was run, when and with what output, one pair of files a day in
//! ~/.local/share/covo/diary: an index, and the outputs it points to. Only the daemon
//! writes them; the window reads them by itself.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Point};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use serde::{Deserialize, Serialize};

use crate::handover::{Blobs, Place};
use crate::proto::Size;
use crate::saved::data_dir;
use crate::schedule::{local, now};

/// Output kept of each command, from the end.
const LONGEST: usize = 1 << 20;
const MOST_LINES: usize = 10_000;
/// Beyond this the oldest days go, whatever their age.
const LARGEST: u64 = 500 << 20;
const DAY: i64 = 86400;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Microseconds since 1970 when it started, so later ones are larger.
    pub id: u64,
    pub command: String,
    /// The name of a saved command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved: Option<u64>,
    #[serde(default)]
    pub folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<u64>,
    pub millis: u64,
    /// Missing when Covo closed it before the end.
    pub status: Option<i32>,
    /// The user stopped it.
    #[serde(default)]
    pub stopped: bool,
    /// Where its output is, and how long.
    #[serde(default)]
    pub place: u64,
    #[serde(default)]
    pub length: u64,
    /// Only the end of the output was kept.
    #[serde(default)]
    pub cut: bool,
    /// Which files it is in.
    #[serde(skip)]
    pub day: String,
}

impl Entry {
    /// Seconds since 1970.
    pub fn at(&self) -> i64 {
        (self.id / 1_000_000) as i64
    }

    pub fn failed(&self) -> bool {
        !self.stopped && self.status.is_some_and(|s| s != 0)
    }

    fn header(&self) -> String {
        format!("\x1e{}\n", self.id)
    }
}

/// Output of a running command.
#[derive(Clone, Default)]
pub struct Capture {
    bytes: Vec<u8>,
    cut: bool,
    /// Hidden by the user from the shell's history: not kept even in memory.
    secret: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FrozenCapture {
    bytes: Place,
    cut: bool,
    secret: bool,
}

impl Capture {
    pub fn new(secret: bool) -> Self {
        Self { secret, ..Default::default() }
    }

    pub fn is_secret(&self) -> bool {
        self.secret
    }

    pub fn freeze(&self, blobs: &mut Blobs) -> FrozenCapture {
        FrozenCapture { bytes: blobs.put(&self.bytes), cut: self.cut, secret: self.secret }
    }

    pub fn thaw(frozen: &FrozenCapture, blobs: &Blobs) -> Self {
        let bytes = blobs.get(frozen.bytes).to_vec();
        Self { bytes, cut: frozen.cut, secret: frozen.secret }
    }

    pub fn add(&mut self, bytes: &[u8]) {
        if self.secret {
            return;
        }
        self.bytes.extend_from_slice(bytes);
        if self.bytes.len() > 2 * LONGEST {
            self.shorten();
        }
    }

    fn shorten(&mut self) {
        if let Some(extra) = self.bytes.len().checked_sub(LONGEST).filter(|e| *e > 0) {
            // From a whole line, not from the middle of an escape code.
            let line = self.bytes[extra..].iter().position(|b| *b == b'\n').map_or(0, |at| at + 1);
            self.bytes.drain(..extra + line);
            self.cut = true;
        }
    }

    /// As it would look on a terminal: progress bars leave their last state, programs that
    /// take the whole screen leave nothing.
    pub fn text(mut self, size: Size) -> (String, bool) {
        self.shorten();
        let config = Config { scrolling_history: MOST_LINES, ..Default::default() };
        let mut term = Term::new(config, &size, VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, &self.bytes);
        parser.stop_sync(&mut term);
        if term.mode().contains(TermMode::ALT_SCREEN) {
            parser.advance(&mut term, b"\x1b[?1049l");
        }
        let start = Point::new(term.topmost_line(), Column(0));
        let text = term.bounds_to_string(start, Point::new(term.bottommost_line(), term.last_column()));
        let lines: Vec<_> = text.lines().map(str::trim_end).collect();
        let full = term.history_size() >= MOST_LINES;
        (lines.join("\n").trim_end().trim_start_matches('\n').to_owned(), self.cut || full)
    }
}

pub fn default_dir() -> PathBuf {
    data_dir().join("diary")
}

enum Order {
    Add(Box<(Entry, Capture, Size)>),
    Forget(Vec<u64>),
    /// How many days to keep. Zero keeps nothing.
    Keep(u32),
    /// Tell when everything before this is done.
    Flush(Sender<()>),
}

/// Writes in a thread of its own.
pub struct Writer {
    orders: Option<Sender<Order>>,
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    /// `changed` is called after each change, or with what went wrong.
    pub fn new(dir: PathBuf, days: u32, changed: impl Fn(io::Result<()>) + Send + 'static) -> Self {
        let (orders, inbox) = mpsc::channel();
        let thread = thread::spawn(move || {
            let mut days = days;
            let mut failed = false;
            let _ = purge(&dir, days, LARGEST);
            loop {
                let result = match inbox.recv_timeout(Duration::from_secs(3600)) {
                    Ok(Order::Add(_)) if days == 0 => continue,
                    Ok(Order::Add(what)) => {
                        let (entry, capture, size) = *what;
                        purge(&dir, days, LARGEST).and_then(|()| add(&dir, entry, capture, size))
                    }
                    Ok(Order::Flush(done)) => {
                        let _ = done.send(());
                        continue;
                    }
                    Ok(Order::Forget(ids)) => forget(&dir, &ids),
                    Ok(Order::Keep(new)) => {
                        days = new;
                        purge(&dir, days, LARGEST)
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        let _ = purge(&dir, days, LARGEST);
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                // Once is enough: with a full disk every command would tell.
                if result.is_ok() || !failed {
                    failed = result.is_err();
                    changed(result);
                }
            }
        });
        Self { orders: Some(orders), thread: Some(thread) }
    }

    fn send(&self, order: Order) {
        if let Some(orders) = &self.orders {
            let _ = orders.send(order);
        }
    }

    pub fn add(&self, entry: Entry, capture: Capture, size: Size) {
        self.send(Order::Add(Box::new((entry, capture, size))));
    }

    /// Finish writing.
    pub fn flush(&self) {
        let (done, wait) = mpsc::channel();
        self.send(Order::Flush(done));
        let _ = wait.recv_timeout(Duration::from_secs(10));
    }

    pub fn forget(&self, ids: Vec<u64>) {
        self.send(Order::Forget(ids));
    }

    pub fn keep(&self, days: u32) {
        self.send(Order::Keep(days));
    }
}

impl Drop for Writer {
    /// Finish writing.
    fn drop(&mut self) {
        self.orders = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn day_of(time: i64) -> String {
    let t = local(time);
    format!("{:04}-{:02}-{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday)
}

fn index(dir: &Path, day: &str) -> PathBuf {
    dir.join(format!("{day}.jsonl"))
}

fn outputs(dir: &Path, day: &str) -> PathBuf {
    dir.join(format!("{day}.out"))
}

fn size(path: PathBuf) -> u64 {
    fs::metadata(path).map_or(0, |m| m.len())
}

/// Days with something, oldest first.
fn days(dir: &Path) -> io::Result<Vec<String>> {
    let files = match fs::read_dir(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        files => files?,
    };
    let mut days: Vec<_> = files
        .flatten()
        .filter_map(|f| {
            let name = f.file_name().into_string().ok()?;
            let day = name.strip_suffix(".jsonl").or(name.strip_suffix(".out"))?;
            // Never touch anything else.
            let ours = day.len() == 10 && day.bytes().all(|b| b.is_ascii_digit() || b == b'-');
            ours.then(|| day.to_owned())
        })
        .collect();
    days.sort();
    days.dedup();
    Ok(days)
}

fn remove_day(dir: &Path, day: &str) -> io::Result<()> {
    for path in [index(dir, day), outputs(dir, day)] {
        match fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => (),
        }
    }
    Ok(())
}

fn purge(dir: &Path, keep: u32, largest: u64) -> io::Result<()> {
    let today = day_of(now());
    // Noon, so that days of 23 or 25 hours do not matter.
    let noon = now() - i64::from(local(now()).tm_hour - 12) * 3600;
    let oldest = day_of(noon - (i64::from(keep) - 1).max(0) * DAY);
    let mut total = 0;
    for day in days(dir)?.iter().rev() {
        total += size(index(dir, day)) + size(outputs(dir, day));
        if keep == 0 || *day < oldest || total > largest && *day != today {
            remove_day(dir, day)?;
        }
    }
    Ok(())
}

/// Only the user may read them.
fn private(options: &mut OpenOptions, path: PathBuf) -> io::Result<File> {
    options.create(true).mode(0o600).open(path)
}

fn add(dir: &Path, mut entry: Entry, capture: Capture, size_: Size) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let day = day_of(now());
    let (mut text, cut) = capture.text(size_);
    // An interactive bash prints it by itself as it ends.
    if entry.saved.is_some() && (text == "exit" || text.ends_with("\nexit")) {
        text.truncate(text.len() - 4);
        text.truncate(text.trim_end().len());
    }
    entry.cut = cut;
    let path = outputs(dir, &day);
    if text.is_empty() {
        entry.cut = false;
    } else if size(path.clone()) > LARGEST {
        // A single day filled everything.
        entry.cut = true;
    } else {
        let mut file = private(OpenOptions::new().append(true), path)?;
        entry.place = file.seek(SeekFrom::End(0))?;
        entry.length = text.len() as u64;
        file.write_all(format!("{}{text}\n", entry.header()).as_bytes())?;
    }
    let mut line = serde_json::to_vec(&entry)?;
    line.push(b'\n');
    private(OpenOptions::new().append(true), index(dir, &day))?.write_all(&line)
}

fn read_day(dir: &Path, day: &str) -> io::Result<Vec<Entry>> {
    let file = match File::open(index(dir, day)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        file => file?,
    };
    let mut entries = Vec::new();
    for line in BufReader::new(file).split(b'\n') {
        // A line cut short by a power failure costs only itself.
        if let Ok(mut entry) = serde_json::from_slice::<Entry>(&line?) {
            day.clone_into(&mut entry.day);
            entries.push(entry);
        }
    }
    Ok(entries)
}

fn forget(dir: &Path, ids: &[u64]) -> io::Result<()> {
    for day in days(dir)? {
        let entries = read_day(dir, &day)?;
        if !entries.iter().any(|e| ids.contains(&e.id)) {
            continue;
        }
        let kept: Vec<_> = entries.into_iter().filter(|e| !ids.contains(&e.id)).collect();
        if kept.is_empty() {
            remove_day(dir, &day)?;
            continue;
        }
        let (new_index, new_outputs) = (dir.join("index.new"), dir.join("outputs.new"));
        let create = |path: &PathBuf| {
            private(OpenOptions::new().write(true).truncate(true), path.clone())
        };
        let (mut lines, mut texts) = (create(&new_index)?, create(&new_outputs)?);
        let mut place = 0;
        for mut entry in kept {
            if entry.length > 0
                && let Ok(text) = output(dir, &entry)
            {
                let record = format!("{}{text}\n", entry.header());
                texts.write_all(record.as_bytes())?;
                (entry.place, entry.length) = (place, text.len() as u64);
                place += record.len() as u64;
            } else {
                entry.length = 0;
            }
            serde_json::to_writer(&lines, &entry)?;
            lines.write_all(b"\n")?;
        }
        // Whoever reads between the two finds that the texts moved.
        fs::rename(new_outputs, outputs(dir, &day))?;
        fs::rename(new_index, index(dir, &day))?;
    }
    Ok(())
}

/// Everything there is, latest first.
pub fn list(dir: &Path) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for day in days(dir)? {
        entries.extend(read_day(dir, &day)?);
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.id));
    Ok(entries)
}

pub fn output(dir: &Path, entry: &Entry) -> io::Result<String> {
    if entry.length == 0 {
        return Ok(String::new());
    }
    let mut file = File::open(outputs(dir, &entry.day))?;
    file.seek(SeekFrom::Start(entry.place))?;
    let header = entry.header();
    let mut bytes = Vec::new();
    file.take(header.len() as u64 + entry.length).read_to_end(&mut bytes)?;
    // It moved: something was deleted meanwhile.
    let text = bytes.strip_prefix(header.as_bytes()).ok_or(io::ErrorKind::NotFound)?;
    Ok(String::from_utf8_lossy(text).into_owned())
}

/// Those with all the words in the command, its name or its output. Stops when `wanted`
/// says that nobody waits for the answer any more.
pub fn search(
    dir: &Path,
    entries: Vec<Entry>,
    query: &str,
    wanted: impl Fn() -> bool,
) -> Option<Vec<Entry>> {
    let query = query.to_lowercase();
    let words: Vec<_> = query.split_whitespace().collect();
    let mut found = Vec::new();
    for entry in entries {
        if !wanted() {
            return None;
        }
        let title = format!("{} {}", entry.name.as_deref().unwrap_or_default(), entry.command);
        let title = title.to_lowercase();
        let missing: Vec<_> = words.iter().filter(|w| !title.contains(**w)).collect();
        if missing.is_empty() || {
            let text = output(dir, &entry).unwrap_or_default().to_lowercase();
            missing.iter().all(|w| text.contains(**w))
        } {
            found.push(entry);
        }
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const SIZE: Size = Size { cols: 40, lines: 10 };

    fn capture(bytes: &[u8]) -> Capture {
        let mut capture = Capture::default();
        capture.add(bytes);
        capture
    }

    fn entry(id: u64, command: &str) -> Entry {
        Entry { id, command: command.into(), status: Some(0), ..Default::default() }
    }

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("covo-diary-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn output_as_seen() {
        let text = |bytes: &[u8]| capture(bytes).text(SIZE).0;
        assert_eq!(text(b"a\r\nb  \r\n\r\n"), "a\nb");
        assert_eq!(text(b"10%\r50%\r100%\r\ndone\r\n"), "100%\ndone");
        assert_eq!(text(b"\x1b[31mred\x1b[0m"), "red");
        // An editor, also when it was killed.
        assert_eq!(text(b"x\r\n\x1b[?1049hfull\x1b[?1049ly\r\n"), "x\ny");
        assert_eq!(text(b"x\r\n\x1b[?1049hfull"), "x");
        // Long lines stay whole.
        assert_eq!(text(&[b'z'; 100]), "z".repeat(100));
    }

    #[test]
    fn long_output_keeps_the_end() {
        let mut long = Capture::default();
        for i in 0..400_000 {
            long.add(format!("line {i}\r\n").as_bytes());
        }
        assert!(long.bytes.len() <= 2 * LONGEST);
        let (text, cut) = long.text(SIZE);
        assert!(cut && text.ends_with("line 399999") && text.starts_with("line "));
        let mut secret = Capture::new(true);
        secret.add(b"token");
        assert!(secret.bytes.is_empty());
    }

    #[test]
    fn written_found_and_forgotten() {
        let dir = dir("all");
        assert!(list(&dir).unwrap().is_empty());
        add(&dir, entry(1, "make"), capture("Error: perché\r\n".as_bytes()), SIZE).unwrap();
        add(&dir, entry(2, "true"), capture(b""), SIZE).unwrap();
        add(&dir, entry(3, "git log"), capture(b"fix make\r\n"), SIZE).unwrap();
        for file in fs::read_dir(&dir).unwrap() {
            assert_eq!(file.unwrap().metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);

        let before = list(&dir).unwrap();
        let ids = |entries: &[Entry]| entries.iter().map(|e| e.id).collect::<Vec<_>>();
        assert_eq!(ids(&before), [3, 2, 1]);
        assert_eq!(output(&dir, &before[2]).unwrap(), "Error: perché");
        assert_eq!(output(&dir, &before[1]).unwrap(), "");
        let find = |query: &str| ids(&search(&dir, before.clone(), query, || true).unwrap());
        assert_eq!(find("MAKE"), [3, 1]);
        assert_eq!(find("git fix"), [3]);
        assert_eq!(find("PERCHÉ make"), [1]);
        assert!(search(&dir, before.clone(), "x", || false).is_none());

        forget(&dir, &[1]).unwrap();
        let after = list(&dir).unwrap();
        assert_eq!(ids(&after), [3, 2]);
        assert_eq!(output(&dir, &after[0]).unwrap(), "fix make");
        // Read with an old index: never someone else's text.
        assert!(output(&dir, &before[2]).is_err() && output(&dir, &before[0]).is_err());
        let left = fs::read_to_string(outputs(&dir, &day_of(now()))).unwrap();
        assert!(!left.contains("perché"));
        forget(&dir, &[2, 3]).unwrap();
        assert!(days(&dir).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_days_go() {
        let dir = dir("old");
        fs::create_dir_all(&dir).unwrap();
        let day = |ago: i64| day_of(now() - ago * DAY);
        let fill = || {
            for ago in [0, 1, 6, 8, 40] {
                fs::write(index(&dir, &day(ago)), [b'x'; 50]).unwrap();
                fs::write(outputs(&dir, &day(ago)), [b'x'; 50]).unwrap();
            }
        };
        fs::write(dir.join("notes.txt"), "mine").unwrap();
        let left = || days(&dir).unwrap().len();
        fill();
        purge(&dir, 30, LARGEST).unwrap();
        assert_eq!(left(), 4);
        purge(&dir, 7, LARGEST).unwrap();
        assert_eq!(left(), 3);
        fill();
        purge(&dir, 90, 250).unwrap();
        assert_eq!(days(&dir).unwrap(), [day(1), day(0)]);
        // Never the day in progress, unless nothing must be kept.
        purge(&dir, 90, 10).unwrap();
        assert_eq!(left(), 1);
        purge(&dir, 0, LARGEST).unwrap();
        assert_eq!(left(), 0);
        assert!(dir.join("notes.txt").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}

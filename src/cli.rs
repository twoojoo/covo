//! What `covo` does from a terminal, besides opening the window.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::time::{Duration, Instant};
use std::{fmt, thread};

use serde_json::json;

use crate::APP_ID;
use crate::ask::{self, Answer, Ask};
use crate::diary;
use crate::proto::{State, Status, TabInfo};
use crate::saved::{Command, Project, Saved, data_dir, expand, project_of, shorten};
use crate::schedule;

const HELP: &str = "\
All your terminals in one place.

Usage:
  covo                       Open the window
  covo <folder>              New terminal in a folder: \"covo .\" for this one
  covo --new-tab             New terminal in the project in view
  covo run <command>         Run a command in a new terminal of Covo
  covo cmd                   List saved commands, with their state
  covo cmd start <name>      Start a saved command
  covo cmd stop <name>       Stop it
  covo cmd restart <name>    Stop it and start it again
  covo cmd logs <name>       Print its output, or that of its last run
  covo project               List projects
  covo quit                  Stop everything and close the window
  covo --version

\"covo run --help\", \"covo cmd --help\" and \"covo project --help\" tell more.
";

const CMD_HELP: &str = "\
Saved commands.

Usage:
  covo cmd [list] [--project <name>] [--json]
  covo cmd start|stop|restart|logs <name> [--project <name>]
  covo cmd start|stop|restart|logs --id <id>

<name> is the name of the command or its short form, as in the SLUG column. Both change
if you rename the command, the id never does: better in scripts.

Options:
  --project <name>    Only in this project: its name, short form or folder
  --project-id <id>   The same, by id
  --json              For other programs

stop waits up to 10 seconds. If the command is still running, stop it again to insist.
";

const RUN_HELP: &str = "\
Run a command in a new terminal of Covo. It goes on when you close this one, and Covo tells
you if it fails or waits for an answer.

Usage:
  covo run [options] [--] <command> [arguments]
  covo run [options] '<command line>'

A single argument is a whole command line, for example 'make && make install'.
It runs here, in the project this folder belongs to, but without the variables set only in
this shell.

Options:
  --project <name>    In this project and in its folder: name, short form or folder
  --project-id <id>   The same, by id
  --folder <folder>   In this folder instead
";

const PROJECT_HELP: &str = "\
Projects.

Usage:
  covo project [list] [--json]
";

const QUIT_HELP: &str = "\
Stop every terminal and command, then close the window and the background service: the same
as Menu > Stop everything and quit. It asks first if something is running.

Usage:
  covo quit [--yes]

Options:
  -y, --yes    Do not ask. Needed where there is no terminal to answer from

Scheduled commands, and those kept alive, start again once you open Covo or log in.
";

const COMPLETION: &str = include_str!("../data/completion.bash");

/// Printed to the user as it is, with the exit code.
struct Failure(u8, String);

impl From<String> for Failure {
    fn from(text: String) -> Self {
        Self(1, text)
    }
}

type Outcome = Result<(), Failure>;

fn usage<T>(text: impl Into<String>) -> Result<T, Failure> {
    Err(Failure(2, text.into()))
}

fn fail<T>(text: impl Into<String>) -> Result<T, Failure> {
    Err(Failure(1, text.into()))
}

/// Carry out a command line and give its exit code. `None` if it is for the window.
pub fn run(args: Vec<OsString>) -> Option<u8> {
    let first = args.first()?.clone();
    let mut rest = Args(args.into_iter().skip(1).collect());
    let outcome = match first.to_str() {
        Some("--new-tab") => return None,
        Some("--version" | "-V") => print(concat!("covo ", env!("CARGO_PKG_VERSION"), "\n")),
        Some("--help" | "-h" | "help") => print(HELP),
        Some("cmd" | "command" | "commands") => cmd(rest),
        Some("project" | "projects" | "proj") => projects(rest),
        Some("run") => run_command(rest),
        Some("quit") => quit(rest),
        Some("completion") => match rest.next().as_deref() {
            Some("bash") => print(COMPLETION),
            _ => usage("Only for bash: covo completion bash"),
        },
        Some("--complete") => complete(rest),
        Some(option) if option.starts_with('-') => {
            usage(format!("Unknown option {option}. See covo --help"))
        }
        _ if Path::new(&first).is_dir() => {
            if rest.0.is_empty() {
                return None;
            }
            usage("One folder at a time. See covo --help")
        }
        _ => {
            let first = first.to_string_lossy();
            usage(format!("“{first}” is neither a command nor a folder. See covo --help"))
        }
    };
    match outcome {
        Ok(()) => Some(0),
        Err(Failure(code, text)) => {
            let _ = writeln!(io::stderr(), "covo: {text}");
            Some(code)
        }
    }
}

/// Nothing wrong if who reads has had enough.
fn print(text: &str) -> Outcome {
    let mut out = io::stdout();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => fail(error.to_string()),
        _ => Ok(()),
    }
}

// ---- Arguments -----------------------------------------------------------

struct Args(std::collections::VecDeque<OsString>);

impl Args {
    fn next(&mut self) -> Option<String> {
        self.0.pop_front().map(|arg| arg.to_string_lossy().into_owned())
    }
}

/// Options shared by the subcommands; each takes those that make sense there.
#[derive(Default)]
struct Options {
    help: bool,
    json: bool,
    yes: bool,
    id: Option<u64>,
    project: Option<String>,
    project_id: Option<u64>,
    folder: Option<PathBuf>,
    words: Vec<String>,
}

impl Options {
    /// With `command`, everything from the first word on is a command with its own options.
    fn parse(mut args: Args, allowed: &[&str], command: bool) -> Result<Self, Failure> {
        let mut options = Self::default();
        while let Some(arg) = args.next() {
            if arg == "--" || command && !arg.starts_with('-') {
                options.words.extend((arg != "--").then_some(arg));
                options.words.extend(std::iter::from_fn(|| args.next()));
                break;
            }
            if !arg.starts_with('-') {
                options.words.push(arg);
                continue;
            }
            let arg = if arg == "-y" { "--yes".to_owned() } else { arg };
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (arg.as_str(), None),
            };
            if matches!(name, "--help" | "-h") {
                options.help = true;
                continue;
            }
            if !allowed.contains(&name) {
                return usage(format!("Unknown option {name}"));
            }
            if name == "--json" {
                options.json = true;
                continue;
            }
            if name == "--yes" {
                options.yes = true;
                continue;
            }
            let Some(value) = inline.or_else(|| args.next()) else {
                return usage(format!("{name} needs a value"));
            };
            let number = || {
                value.parse().map_err(|_| Failure(2, format!("{name} needs a number, not “{value}”")))
            };
            match name {
                "--id" => options.id = Some(number()?),
                "--project-id" => options.project_id = Some(number()?),
                "--project" => options.project = Some(value),
                _ => options.folder = Some(value.into()),
            }
        }
        if options.project.is_some() && options.project_id.is_some() {
            return usage("Use either --project or --project-id");
        }
        Ok(options)
    }

    fn project<'a>(&self, all: &'a [Project]) -> Result<Option<&'a Project>, Failure> {
        if let Some(id) = self.project_id {
            let found = all.iter().find(|p| p.id == id);
            return found.map(Some).ok_or_else(|| Failure(1, format!("No project has id {id}")));
        }
        let Some(wanted) = &self.project else { return Ok(None) };
        // A folder is never mistaken for a name, nor the other way round.
        let found: Vec<_> = if wanted.contains('/') || matches!(wanted.as_str(), "." | ".." | "~") {
            let real = |path: PathBuf| path.canonicalize().unwrap_or(path);
            let folder = real(expand(wanted));
            all.iter().filter(|p| real(expand(&p.folder)) == folder).collect()
        } else {
            all.iter().filter(|p| matches(wanted, &p.name)).collect()
        };
        match found[..] {
            [project] => Ok(Some(project)),
            [] => {
                let names: Vec<_> = all.iter().map(|p| slug_or(&p.name, "project", p.id)).collect();
                fail(format!("No project “{wanted}”. There are: {}", names.join(", ")))
            }
            _ => {
                let lines: Vec<_> = found
                    .iter()
                    .map(|p| format!("  --project-id {}  {} ({})", p.id, clean(&p.name), folder(p)))
                    .collect();
                fail(format!("More than one project is “{wanted}”:\n{}", lines.join("\n")))
            }
        }
    }
}

// ---- Names -----------------------------------------------------------------

/// Longer ones are cut, at a word if possible.
const LONGEST: usize = 40;

/// A name that needs no quotes: lowercase letters and digits, with dashes for the rest.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(out.trim_end_matches('-').len());
    if let Some((end, _)) = out.char_indices().nth(LONGEST) {
        let whole = out[end..].starts_with('-');
        let word = out[..end].rfind('-').filter(|at| !whole && *at > end / 2);
        out.truncate(word.unwrap_or(end));
    }
    out
}

fn slug_or(name: &str, kind: &str, id: u64) -> String {
    Some(slug(name)).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("{kind}-{id}"))
}

fn matches(wanted: &str, name: &str) -> bool {
    let short = slug(name);
    wanted.to_lowercase() == name.to_lowercase() || !short.is_empty() && slug(wanted) == short
}

/// Names go to a terminal, which obeys control characters.
fn clean(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn folder(project: &Project) -> String {
    clean(&shorten(&expand(&project.folder)))
}

fn find_command<'a>(
    state: &'a State,
    project: Option<&Project>,
    id: Option<u64>,
    words: &[String],
) -> Result<&'a Command, Failure> {
    let wanted = match (id, words) {
        (Some(id), []) => {
            let found = state.commands.iter().find(|c| c.id == id);
            return found.ok_or_else(|| Failure(1, format!("No saved command has id {id}")));
        }
        (None, [name]) => name,
        (None, []) => return usage("Which command? Give its name or --id. “covo cmd” lists them"),
        (Some(_), _) => return usage("Give either a name or --id"),
        _ => return usage("One command at a time. Put names with spaces between quotes"),
    };
    let all = || state.commands.iter().filter(|c| project.is_none_or(|p| c.project == Some(p.id)));
    let found: Vec<_> = all().filter(|c| matches(wanted, c.name())).collect();
    match found[..] {
        [command] => Ok(command),
        [] => {
            let short = slug(wanted);
            let similar: Vec<_> = all()
                .map(|c| slug_or(c.name(), "cmd", c.id))
                .filter(|s| short.split('-').any(|word| !word.is_empty() && s.contains(word)))
                .collect();
            let place = project.map(|p| format!(" in {}", clean(&p.name))).unwrap_or_default();
            let hint = match similar[..] {
                [] => "“covo cmd” lists them".to_owned(),
                _ => format!("Similar: {}", similar.join(", ")),
            };
            fail(format!("No saved command “{wanted}”{place}. {hint}"))
        }
        _ => {
            let lines: Vec<_> = found
                .iter()
                .map(|c| {
                    let project = state.projects.iter().find(|p| Some(p.id) == c.project);
                    let project = project.map_or("no project".into(), |p| clean(&p.name));
                    format!("  --id {}  {} ({project})", c.id, clean(c.name()))
                })
                .collect();
            fail(format!("More than one command is “{wanted}”:\n{}", lines.join("\n")))
        }
    }
}

// ---- State -----------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Health {
    Idle,
    Running,
    Restarting,
    Asking,
    Failed,
}

impl Health {
    fn of(tab: &TabInfo) -> Self {
        match tab.status {
            Status::Running if tab.asking.is_some() => Self::Asking,
            Status::Running => Self::Running,
            Status::Waiting => Self::Restarting,
            Status::Failed(_) => Self::Failed,
            Status::Idle => Self::Idle,
        }
    }

    fn of_command(state: &State, id: u64) -> Self {
        match state.tabs.iter().find(|t| t.saved == Some(id)) {
            Some(tab) => Self::of(tab),
            None if state.failure(id).is_some() => Self::Failed,
            None => Self::Idle,
        }
    }

    /// For programs: these must not change.
    fn key(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Restarting => "restarting",
            Self::Asking => "asking",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for Health {
    fn fmt(&self, out: &mut fmt::Formatter) -> fmt::Result {
        out.pad(if *self == Self::Asking { "waiting for you" } else { self.key() })
    }
}

/// Listing does not start the daemon: without it nothing runs.
fn state() -> Result<State, Failure> {
    let Some(stream) = ask::find()? else {
        let path = Saved::default_path();
        let saved = Saved::peek(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        return Ok(State { commands: saved.commands, projects: saved.projects, ..Default::default() });
    };
    match send(stream, &Ask::State)? {
        Answer::State(state) => Ok(*state),
        _ => fail("Unexpected answer from Covo"),
    }
}

fn send(stream: std::os::unix::net::UnixStream, ask: &Ask) -> Result<Answer, Failure> {
    match ask::ask(stream, ask) {
        Ok(Answer::Problem { text }) => fail(text),
        Ok(answer) => Ok(answer),
        Err(error) => fail(format!("Covo does not answer: {error}")),
    }
}

/// Columns as wide as needed, two spaces apart.
fn table(rows: &[Vec<String>]) -> String {
    let columns = rows.first().map_or(0, Vec::len);
    let width = |i: usize| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
    let widths: Vec<_> = (0..columns).map(width).collect();
    let mut out = String::new();
    for row in rows {
        let cells = row.iter().zip(&widths).map(|(cell, width)| format!("{cell:width$}"));
        out.push_str(cells.collect::<Vec<_>>().join("  ").trim_end());
        out.push('\n');
    }
    out
}

fn short(text: &str) -> String {
    let text = clean(text);
    match text.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

fn header(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn print_json(value: &serde_json::Value) -> Outcome {
    print(&format!("{value:#}\n"))
}

// ---- covo cmd --------------------------------------------------------------

fn cmd(args: Args) -> Outcome {
    let allowed = ["--json", "--id", "--project", "--project-id"];
    let mut options = Options::parse(args, &allowed, false)?;
    if options.help {
        return print(CMD_HELP);
    }
    let action = if options.words.is_empty() { "list".into() } else { options.words.remove(0) };
    match action.as_str() {
        "list" | "ls" => {
            if !options.words.is_empty() || options.id.is_some() {
                return usage("Only --project and --json go with the list");
            }
            let state = state()?;
            list_commands(&state, options.project(&state.projects)?, options.json)
        }
        "start" | "stop" | "restart" | "logs" => {
            if options.json {
                return usage("--json is only for the list");
            }
            let state = state()?;
            let project = options.project(&state.projects)?;
            if options.id.is_some() && project.is_some() {
                return usage("--id is enough, without a project");
            }
            let command = find_command(&state, project, options.id, &options.words)?;
            act(&action, &state, command)
        }
        "help" => print(CMD_HELP),
        _ => usage(format!("Unknown action “{action}”. See covo cmd --help")),
    }
}

fn list_commands(state: &State, project: Option<&Project>, json: bool) -> Outcome {
    let all = state.commands.iter().filter(|c| project.is_none_or(|p| c.project == Some(p.id)));
    let project_of = |c: &Command| state.projects.iter().find(|p| Some(p.id) == c.project);
    let next = |id: u64| state.next.iter().find(|n| n.0 == id).map(|n| n.1);
    if json {
        let all = all.map(|c| {
            json!({
                "id": c.id,
                "slug": slug_or(c.name(), "cmd", c.id),
                "name": c.name(),
                "command": c.command,
                "folder": expand(&c.folder),
                "project": project_of(c).map(|p| json!({
                    "id": p.id,
                    "slug": slug_or(&p.name, "project", p.id),
                    "name": p.name,
                })),
                "state": Health::of_command(state, c.id).key(),
                "failure": state.failure(c.id),
                "next_run": next(c.id),
            })
        });
        return print_json(&all.collect());
    }
    let mut rows = vec![header(&["ID", "SLUG", "NAME", "PROJECT", "STATE", "NEXT RUN"])];
    rows.extend(all.map(|c| {
        vec![
            c.id.to_string(),
            slug_or(c.name(), "cmd", c.id),
            short(c.name()),
            project_of(c).map_or("-".into(), |p| short(&p.name)),
            Health::of_command(state, c.id).to_string(),
            next(c.id).map_or("-".into(), |at| schedule::moment(at, schedule::now())),
        ]
    }));
    if rows.len() == 1 {
        eprintln!("No saved commands{}.", if project.is_some() { " in this project" } else { "" });
        return Ok(());
    }
    print(&table(&rows))
}

fn act(action: &str, state: &State, command: &Command) -> Outcome {
    let (id, name) = (command.id, clean(command.name()));
    match action {
        "start" | "restart" => {
            let ask = match action {
                "start" => Ask::Start { command: id },
                _ => Ask::Restart { command: id },
            };
            match send(ask::find_or_start()?, &ask)? {
                Answer::Already => print(&format!("“{name}” is already running\n")),
                _ => print(&format!("“{name}” {action}ed\n")),
            }
        }
        "stop" => {
            let Some(stream) = ask::find()? else {
                return print(&format!("“{name}” is not running\n"));
            };
            if let Answer::Already = send(stream, &Ask::Stop { command: id })? {
                return print(&format!("“{name}” is not running\n"));
            }
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(10) {
                if !self::state()?.tabs.iter().any(|t| t.saved == Some(id)) {
                    return print(&format!("“{name}” stopped\n"));
                }
                thread::sleep(Duration::from_millis(100));
            }
            fail(format!("“{name}” is still running. Stop it again to insist"))
        }
        _ => logs(state, id, &name),
    }
}

fn logs(state: &State, id: u64, name: &str) -> Outcome {
    let end = |text: String| if text.is_empty() { text } else { text + "\n" };
    if state.tabs.iter().any(|t| t.saved == Some(id))
        && let Some(stream) = ask::find()?
        && let Answer::Output { text } = send(stream, &Ask::Output { command: id })?
    {
        return print(&end(text));
    }
    let dir = data_dir().join("diary");
    let entries = diary::list(&dir).unwrap_or_default();
    let Some(entry) = entries.into_iter().find(|e| e.saved == Some(id)) else {
        return fail(format!("“{name}” is not running, and the history has no earlier run"));
    };
    let text = diary::output(&dir, &entry).map_err(|e| format!("Cannot read the history: {e}"))?;
    let how = match entry.status {
        _ if entry.stopped => "stopped".to_owned(),
        Some(0) => "ended well".to_owned(),
        Some(status) => format!("exit code {status}"),
        None => "interrupted".to_owned(),
    };
    // Apart from the output, which may go to a file.
    let _ = io::stdout().flush();
    eprintln!("Not running. Last run: {}, {how}", schedule::past(entry.at(), schedule::now()));
    print(&end(text))
}

// ---- covo project ----------------------------------------------------------

fn projects(args: Args) -> Outcome {
    let options = Options::parse(args, &["--json"], false)?;
    if options.help {
        return print(PROJECT_HELP);
    }
    match options.words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] | ["list" | "ls"] => (),
        ["help"] => return print(PROJECT_HELP),
        _ => return usage("Projects can only be listed. See covo project --help"),
    }
    let state = state()?;
    let tabs = |id: u64| state.tabs.iter().filter(move |t| t.project == Some(id));
    // Hidden ones are not terminals for the user, but their commands do count.
    let open = |id: u64| tabs(id).filter(|t| !t.hidden).count();
    let healths = |id: u64| -> Vec<Health> {
        let commands = state.commands.iter().filter(|c| c.project == Some(id));
        let ended = commands.filter(|c| !state.tabs.iter().any(|t| t.saved == Some(c.id)));
        let ended = ended.map(|c| Health::of_command(&state, c.id));
        tabs(id).map(Health::of).chain(ended).collect()
    };
    let worst = [Health::Failed, Health::Asking, Health::Restarting, Health::Running];
    let worst = |healths: &[Health]| {
        let count = |h: &Health| healths.iter().filter(|x| *x == h).count();
        worst.into_iter().map(|h| (h, count(&h))).find(|w| w.1 > 0)
    };
    if options.json {
        let all = state.projects.iter().map(|p| {
            json!({
                "id": p.id,
                "slug": slug_or(&p.name, "project", p.id),
                "name": p.name,
                "folder": expand(&p.folder),
                "terminals": open(p.id),
                "state": worst(&healths(p.id)).map_or("idle", |w| w.0.key()),
            })
        });
        return print_json(&all.collect());
    }
    if state.projects.is_empty() {
        eprintln!("No projects.");
        return Ok(());
    }
    let mut rows = vec![header(&["ID", "SLUG", "NAME", "FOLDER", "TERMINALS", "STATE"])];
    rows.extend(state.projects.iter().map(|p| {
        vec![
            p.id.to_string(),
            slug_or(&p.name, "project", p.id),
            short(&p.name),
            folder(p),
            open(p.id).to_string(),
            worst(&healths(p.id)).map_or("idle".into(), |(h, count)| format!("{count} {h}")),
        ]
    }));
    print(&table(&rows))
}

// ---- covo run --------------------------------------------------------------

fn run_command(args: Args) -> Outcome {
    let options = Options::parse(args, &["--project", "--project-id", "--folder"], true)?;
    if options.help {
        return print(RUN_HELP);
    }
    let command = command_line(&options.words);
    if command.trim().is_empty() {
        return usage("Run what? See covo run --help");
    }
    let state = state()?;
    let project = options.project(&state.projects)?;
    let folder = match (&options.folder, project) {
        // The shell expands ~ only at the start of a word, not in --folder=~/x.
        (Some(folder), _) => folder.to_str().map_or_else(|| folder.clone(), expand),
        (None, Some(project)) => expand(&project.folder),
        (None, None) => ".".into(),
    };
    let folder = match folder.canonicalize() {
        Ok(folder) if folder.is_dir() => folder,
        _ => return fail(format!("Folder {} does not exist", folder.display())),
    };
    let id = project.map(|p| p.id).or_else(|| project_of(&state.projects, &folder));
    let name = state.projects.iter().find(|p| Some(p.id) == id).map(|p| clean(&p.name));
    let place = clean(&shorten(&folder));
    send(ask::find_or_start()?, &Ask::Run { folder, project: id, command })?;
    print(&format!("Started in Covo: {}, {place}\n", name.as_deref().unwrap_or("Other")))
}

/// One argument is a command line already; more are words to put back together.
fn command_line(words: &[String]) -> String {
    let plain = |c: char| c.is_alphanumeric() || "-_=+./:,@%".contains(c);
    let quote = |word: &String| {
        if !word.is_empty() && word.chars().all(plain) {
            word.clone()
        } else {
            format!("'{}'", word.replace('\'', r"'\''"))
        }
    };
    match words {
        [line] => line.clone(),
        _ => words.iter().map(quote).collect::<Vec<_>>().join(" "),
    }
}

// ---- covo quit -------------------------------------------------------------

fn quit(args: Args) -> Outcome {
    let options = Options::parse(args, &["--yes"], false)?;
    if options.help {
        return print(QUIT_HELP);
    }
    if !options.words.is_empty() {
        return usage("quit stops everything. For one command: covo cmd stop <name>");
    }
    if !ask::is_running() {
        close_window()?;
        return print("Covo is not running\n");
    }
    if !options.yes
        && let Some(question) = question(state().ok().as_ref())
        && !confirm(&question)?
    {
        return fail("Nothing was stopped");
    }
    // First: a window that loses the service starts it again.
    close_window()?;
    ask::shut_down()?;
    print("Covo stopped\n")
}

/// What to ask before stopping everything, if anything would be lost. No state means that
/// the service is too old to tell.
fn question(state: Option<&State>) -> Option<String> {
    let mut text = String::new();
    match state {
        None => text.push_str("The background service is a previous version: what is running is not known.\n"),
        Some(state) => {
            let active = |t: &&TabInfo| !matches!(Health::of(t), Health::Idle | Health::Failed);
            let lines: Vec<_> =
                state.tabs.iter().filter(active).map(|t| format!("  {}\n", short(&t.name))).collect();
            if !lines.is_empty() {
                text = format!("Still running:\n{}", lines.concat());
            }
            if !state.next.is_empty() {
                text.push_str(
                    "Scheduled commands will not start until you open Covo or log in again.\n",
                );
            }
        }
    }
    (!text.is_empty()).then(|| text + "Stop everything and quit Covo? [y/N] ")
}

/// Asks on the terminal itself, as the standard input may be a script being run.
fn confirm(question: &str) -> Result<bool, Failure> {
    let Ok(mut terminal) = File::options().read(true).write(true).open("/dev/tty") else {
        return usage("There is no terminal to ask for confirmation. To go ahead: covo quit --yes");
    };
    let mut answer = String::new();
    terminal
        .write_all(question.as_bytes())
        .and_then(|()| BufReader::new(&terminal).read_line(&mut answer))
        .map_err(|e| format!("Cannot ask for confirmation: {e}"))?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

fn close_window() -> Outcome {
    let call = |to: &str, path: &str, rest: &[&str]| {
        let mut gdbus = Process::new("gdbus");
        gdbus.args(["call", "--session", "--dest", to, "--object-path", path, "--method"]);
        let output = gdbus.args(rest).stdin(Stdio::null()).output();
        output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
    };
    // Without a desktop there is no answer, and no window.
    let is_open = || {
        let bus = "org.freedesktop.DBus";
        call(bus, "/org/freedesktop/DBus", &["org.freedesktop.DBus.NameHasOwner", APP_ID])
            .contains("true")
    };
    if !is_open() {
        return Ok(());
    }
    let path = format!("/{}", APP_ID.replace('.', "/"));
    call(APP_ID, &path, &["org.gtk.Actions.Activate", "quit", "[]", "{}"]);
    let start = Instant::now();
    while is_open() {
        if start.elapsed() > Duration::from_secs(10) {
            return fail("The window does not close, so nothing was stopped");
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

// ---- Completion ------------------------------------------------------------

/// Names for the shell to choose from, one per line. From the file, to be quick and
/// not to start anything.
fn complete(mut args: Args) -> Outcome {
    let Ok(saved) = Saved::peek(&Saved::default_path()) else { return Ok(()) };
    let names: Vec<_> = match args.next().as_deref() {
        Some("cmd") => saved.commands.iter().map(|c| slug_or(c.name(), "cmd", c.id)).collect(),
        Some("project") => {
            saved.projects.iter().map(|p| slug_or(&p.name, "project", p.id)).collect()
        }
        _ => Vec::new(),
    };
    print(&names.iter().map(|n| format!("{n}\n")).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Args {
        Args(words.iter().map(Into::into).collect())
    }

    fn error<T>(result: Result<T, Failure>) -> String {
        result.err().map(|f| f.1).unwrap_or_default()
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Port forward DB"), "port-forward-db");
        assert_eq!(slug("  API: dev (v2)! "), "api-dev-v2");
        assert_eq!(slug("Città"), "città");
        assert_eq!(slug("!?"), "");
        let long = slug("ssh -N -L 5432:localhost:5432 someone@example.com -p 2222");
        assert_eq!(long, "ssh-n-l-5432-localhost-5432-someone");
        assert_eq!(slug(&"à".repeat(60)).chars().count(), LONGEST);
        assert!(matches("port-forward-db", "Port forward DB"));
        assert!(matches("PORT FORWARD db", "Port forward DB"));
        assert!(!matches("!!", "??") && !matches("port", "Port forward DB"));
    }

    #[test]
    fn finds_commands() {
        let command = |id, label: &str, project| Command {
            id,
            label: label.into(),
            project,
            ..Default::default()
        };
        let project = |id, name: &str| Project { id, name: name.into(), folder: "/".into() };
        let state = State {
            commands: vec![
                command(1, "Dev", Some(1)),
                command(2, "dev!", Some(2)),
                command(3, "Backup DB", None),
            ],
            projects: vec![project(1, "Api"), project(2, "Web")],
            ..Default::default()
        };
        let find = |project, id, name: Option<&str>| {
            let words: Vec<_> = name.into_iter().map(String::from).collect();
            find_command(&state, project, id, &words).map(|c| c.id)
        };
        assert_eq!(find(None, None, Some("backup-db")).ok(), Some(3));
        assert_eq!(find(None, Some(2), None).ok(), Some(2));
        assert_eq!(find(Some(&state.projects[1]), None, Some("dev")).ok(), Some(2));
        let both = error(find(None, None, Some("dev")));
        assert!(both.contains("--id 1  Dev (Api)") && both.contains("--id 2"), "{both}");
        assert!(error(find(None, None, Some("backup"))).contains("Similar: backup-db"));
        assert!(error(find(None, Some(9), None)).contains("id 9"));
        assert!(error(find(None, None, None)).contains("Which command"));
    }

    #[test]
    fn options() {
        let run = |words: &[&str]| Options::parse(args(words), &["--project", "--folder"], true);
        let o = run(&["--project", "api", "--", "ls", "--json", "--"]).ok().unwrap();
        assert_eq!((o.project.as_deref(), &o.words[..]), (Some("api"), &["ls", "--json", "--"].map(String::from)[..]));
        let o = run(&["--folder=/tmp", "npm", "--help"]).ok().unwrap();
        assert_eq!((o.help, o.words.len(), o.folder), (false, 2, Some("/tmp".into())));
        assert!(error(run(&["--id", "1", "ls"])).contains("Unknown option --id"));
        assert!(error(run(&["--project"])).contains("needs a value"));
        let list = Options::parse(args(&["start", "a", "--id", "x"]), &["--id"], false);
        assert!(error(list).contains("needs a number"));
    }

    #[test]
    fn asks_before_quitting() {
        let tab = |name: &str, status| TabInfo {
            id: 1,
            name: name.into(),
            custom_name: None,
            status,
            folder: None,
            command: None,
            can_restart: false,
            saved: None,
            stops: 0,
            hidden: false,
            project: None,
            asking: None,
            outcome: None,
        };
        let mut state = State { tabs: vec![tab("bash", Status::Idle)], ..Default::default() };
        assert_eq!(question(Some(&state)), None);
        state.tabs.push(tab("dev\x1b server", Status::Running));
        let text = question(Some(&state)).unwrap();
        assert!(text.contains("  dev  server\n") && !text.contains("bash"), "{text}");
        state.tabs.clear();
        state.next.push((1, 0));
        assert!(question(Some(&state)).unwrap().contains("Scheduled"));
        assert!(question(None).unwrap().contains("previous version"));
    }

    #[test]
    fn command_lines() {
        let line = |words: &[&str]| command_line(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        assert_eq!(line(&["make && make install"]), "make && make install");
        assert_eq!(line(&["npm", "run", "build"]), "npm run build");
        assert_eq!(line(&["echo", "a b", "it's", "$HOME", ""]), r"echo 'a b' 'it'\''s' '$HOME' ''");
    }

    #[test]
    fn innermost_project() {
        let project = |id, folder: &str| Project { id, name: String::new(), folder: folder.into() };
        let all = [project(1, "/usr"), project(2, "/usr/share"), project(3, "/usr/share")];
        let of = |folder: &str| project_of(&all, Path::new(folder));
        assert_eq!(of("/usr/share/doc"), Some(2));
        assert_eq!(of("/usr/bin"), Some(1));
        assert_eq!(of("/usr"), Some(1));
        assert_eq!(of("/etc"), None);
        // Not just the same letters.
        assert_eq!(of("/usr2"), None);
    }
}

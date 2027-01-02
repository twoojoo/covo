//! Commands and projects the user keeps, stored in ~/.config/covo/saved.json.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::schedule::Schedule;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Command {
    /// Tells commands apart. Zero until it is saved for the first time.
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub label: String,
    pub command: String,
    /// Empty means the home folder.
    #[serde(default)]
    pub folder: String,
    /// Start it again whenever it stops.
    #[serde(default)]
    pub keep_alive: bool,
    /// Start it when the user logs in.
    #[serde(default)]
    pub at_login: bool,
    /// Tell the user when it ends well. Failures are told anyway.
    #[serde(default)]
    pub notify: bool,
    /// Started and stopped along with the others of its project that have this.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub with_project: bool,
    /// Not together with keep alive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Schedule>,
    #[serde(default)]
    pub project: Option<u64>,
}

/// A group of terminals and commands.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// Zero until it is saved for the first time.
    pub id: u64,
    pub name: String,
    /// Where its new terminals open. Empty means the home folder.
    #[serde(default)]
    pub folder: String,
}

impl Project {
    pub fn from_folder(folder: &Path) -> Self {
        let name = folder.file_name().unwrap_or(folder.as_os_str());
        Self {
            name: name.to_string_lossy().into_owned(),
            folder: shorten(folder),
            ..Default::default()
        }
    }
}

/// The project a folder belongs to: the innermost, as one may contain others.
pub fn project_of(projects: &[Project], folder: &Path) -> Option<u64> {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.into());
    let folder = real(folder);
    let inside = projects.iter().map(|p| (real(&expand(&p.folder)), p.id));
    let inside = inside.filter(|(root, _)| folder.starts_with(root));
    // The first of those with the same folder.
    inside.rev().max_by_key(|(root, _)| root.components().count()).map(|(_, id)| id)
}

impl Command {
    pub fn name(&self) -> &str {
        if self.label.is_empty() {
            self.command.lines().next().unwrap_or_default()
        } else {
            &self.label
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Saved {
    #[serde(default)]
    pub commands: Vec<Command>,
    #[serde(default)]
    pub projects: Vec<Project>,
    /// From before projects, which replace them.
    #[serde(default, skip_serializing)]
    folders: Vec<String>,
    /// How long terminals nobody typed in stay open. Zero is forever.
    #[serde(default = "default_close_unused")]
    pub close_unused_secs: u32,
    /// How many days the diary goes back. Zero is off.
    #[serde(default = "default_diary_days")]
    pub diary_days: u32,
    /// Open the same terminals again after a logout or a shutdown.
    #[serde(default = "default_reopen")]
    pub reopen: bool,
    /// Highest ids ever used: the diary still has what was deleted.
    #[serde(default)]
    last_command: u64,
    #[serde(default)]
    last_project: u64,
    #[serde(skip)]
    path: PathBuf,
}

fn default_close_unused() -> u32 {
    60
}

fn default_diary_days() -> u32 {
    30
}

fn default_reopen() -> bool {
    true
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            projects: Vec::new(),
            folders: Vec::new(),
            close_unused_secs: default_close_unused(),
            diary_days: default_diary_days(),
            reopen: default_reopen(),
            last_command: 0,
            last_project: 0,
            path: PathBuf::new(),
        }
    }
}

impl Saved {
    pub fn default_path() -> PathBuf {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let config = config.filter(|d| d.is_absolute()).unwrap_or_else(|| home().join(".config"));
        config.join("covo/saved.json")
    }

    /// An unreadable file is set aside, never overwritten. The message says where.
    pub fn load(path: PathBuf) -> (Self, Option<String>) {
        let mut problem = None;
        let mut saved = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Self>(&bytes).unwrap_or_else(|error| {
                let aside = path.with_extension("json.broken");
                let _ = fs::rename(&path, &aside);
                problem = Some(format!("{}: {error}", aside.display()));
                Self::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::first(),
            Err(_) => Self::default(),
        };
        saved.path = path;
        let highest = saved.commands.iter().map(|c| c.id).max().unwrap_or(0);
        saved.last_command = saved.last_command.max(highest);
        for command in saved.commands.iter_mut().filter(|c| c.id == 0) {
            saved.last_command += 1;
            command.id = saved.last_command;
        }
        if !saved.folders.is_empty()
            && let Err(error) = saved.folders_to_projects()
        {
            problem = Some(format!("{}: {error}", saved.path.display()));
        }
        let known: Vec<_> = saved.projects.iter().map(|p| p.id).collect();
        for command in &mut saved.commands {
            command.project = command.project.filter(|p| known.contains(p));
        }
        (saved, problem)
    }

    /// As it is in the file, for reading only: not even an unreadable file is touched.
    pub fn peek(path: &Path) -> io::Result<Self> {
        match fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::first()),
            Err(error) => Err(error),
        }
    }

    /// What there is before anything is saved.
    fn first() -> Self {
        let home = Project { id: 1, name: "Home".into(), folder: "~".into() };
        Self { projects: vec![home], ..Default::default() }
    }

    /// The file as it was stays next to the new one.
    fn folders_to_projects(&mut self) -> io::Result<()> {
        for folder in std::mem::take(&mut self.folders) {
            self.add_project(Project::from_folder(Path::new(&folder)));
        }
        fs::copy(&self.path, self.path.with_extension("json.before-projects"))?;
        self.store()
    }

    fn add_project(&mut self, mut project: Project) -> u64 {
        let highest = self.projects.iter().map(|p| p.id).max().unwrap_or(0);
        let id = self.last_project.max(highest) + 1;
        self.last_project = id;
        project.id = id;
        self.projects.push(project);
        id
    }

    /// Add a project, or replace the one with the same id. Returns its id.
    pub fn put_project(&mut self, project: Project) -> (u64, io::Result<()>) {
        let id = match self.projects.iter_mut().find(|p| p.id == project.id) {
            Some(old) => {
                *old = project;
                old.id
            }
            None => self.add_project(project),
        };
        (id, self.store())
    }

    /// Its commands stay, in no project.
    pub fn remove_project(&mut self, id: u64) -> io::Result<()> {
        self.last_project = self.last_project.max(id);
        self.projects.retain(|p| p.id != id);
        for command in self.commands.iter_mut().filter(|c| c.project == Some(id)) {
            command.project = None;
        }
        self.store()
    }

    pub fn move_project(&mut self, id: u64, before: Option<u64>) -> io::Result<()> {
        move_before(&mut self.projects, id, before, |p| p.id);
        self.store()
    }

    pub fn has_project(&self, id: u64) -> bool {
        self.projects.iter().any(|p| p.id == id)
    }

    /// Add a command, or replace the one with the same id.
    pub fn put(&mut self, mut command: Command) -> io::Result<()> {
        match self.commands.iter_mut().find(|c| c.id == command.id) {
            Some(old) => *old = command,
            None => {
                self.last_command += 1;
                command.id = self.last_command;
                self.commands.push(command);
            }
        }
        self.store()
    }

    pub fn remove(&mut self, id: u64) -> io::Result<()> {
        self.commands.retain(|c| c.id != id);
        self.store()
    }

    pub fn move_command(
        &mut self,
        id: u64,
        before: Option<u64>,
        project: Option<u64>,
    ) -> io::Result<()> {
        self.commands.iter_mut().filter(|c| c.id == id).for_each(|c| c.project = project);
        move_before(&mut self.commands, id, before, |c| c.id);
        self.store()
    }

    /// Whether something must happen even if the user never opens the window.
    pub fn needs_login(&self) -> bool {
        self.commands.iter().any(|c| c.at_login || c.keep_alive || c.schedule.is_some())
    }

    pub fn set_close_unused(&mut self, secs: u32) -> io::Result<()> {
        self.close_unused_secs = secs;
        self.store()
    }

    pub fn set_reopen(&mut self, on: bool) -> io::Result<()> {
        self.reopen = on;
        self.store()
    }

    pub fn set_diary_days(&mut self, days: u32) -> io::Result<()> {
        self.diary_days = days;
        self.store()
    }

    /// Commands may hold secrets, so only the user can read the file.
    fn store(&self) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let new = self.path.with_extension("json.new");
        let _ = fs::remove_file(&new);
        let mut file =
            fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        fs::rename(new, &self.path)
    }
}

/// Put an item right before another one, or last.
pub fn move_before<T>(items: &mut Vec<T>, id: u64, before: Option<u64>, key: impl Fn(&T) -> u64) {
    if before == Some(id) {
        return;
    }
    let Some(from) = items.iter().position(|i| key(i) == id) else { return };
    let item = items.remove(from);
    let to = before.and_then(|b| items.iter().position(|i| key(i) == b));
    items.insert(to.unwrap_or(items.len()), item);
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| "/".into(), PathBuf::from)
}

pub fn data_dir() -> PathBuf {
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let data = data.filter(|d| d.is_absolute()).unwrap_or_else(|| home().join(".local/share"));
    data.join("covo")
}

/// Expand a leading `~`; empty means home.
pub fn expand(folder: &str) -> PathBuf {
    let home = home();
    match folder.trim() {
        "" | "~" => home,
        folder => match folder.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => folder.into(),
        },
    }
}

/// The opposite, for display.
pub fn shorten(path: &Path) -> String {
    match path.strip_prefix(home()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("covo-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir.join("saved.json")
    }

    #[test]
    fn survives_a_restart() {
        let path = file("restart");
        let (mut saved, problem) = Saved::load(path.clone());
        assert!(problem.is_none());
        let command = |label: &str| Command {
            label: label.into(),
            command: "echo 'a \"b\"'".into(),
            ..Default::default()
        };
        saved.put(command("uno")).unwrap();
        saved.put(command("due")).unwrap();
        let (project, result) = saved.put_project(Project::from_folder(Path::new("/tmp")));
        result.unwrap();
        saved.move_command(saved.commands[0].id, None, Some(project)).unwrap();

        let (mut again, _) = Saved::load(path.clone());
        assert_eq!(again.commands, saved.commands);
        assert_eq!(again.projects, saved.projects);
        assert_eq!(again.commands[1].project, Some(project));

        let edited = Command { label: "tre".into(), ..again.commands[0].clone() };
        again.put(edited).unwrap();
        again.remove_project(project).unwrap();
        assert_eq!(again.commands[1].project, None);
        again.remove(again.commands[1].id).unwrap();
        let (last, _) = Saved::load(path.clone());
        assert_eq!(last.commands.len(), 1);
        assert_eq!(last.commands[0].name(), "tre");
        assert_eq!(last.projects.len(), 1);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn starts_with_home() {
        let path = file("first");
        let (mut saved, problem) = Saved::load(path.clone());
        assert!(problem.is_none() && saved.commands.is_empty());
        let projects: Vec<_> = saved.projects.iter().map(|p| (p.id, p.name.as_str())).collect();
        assert_eq!(projects, [(1, "Home")]);
        assert_eq!(expand(&saved.projects[0].folder), home());
        // Once deleted, it does not come back.
        saved.remove_project(1).unwrap();
        let (mut again, _) = Saved::load(path.clone());
        assert!(again.projects.is_empty());
        // Nor does its number, which the diary still knows.
        assert_eq!(again.put_project(Project::default()).0, 2);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn folders_become_projects() {
        let path = file("folders");
        let old = r#"{"commands": [{"id": 3, "command": "ls"}], "folders": ["/srv/api", "/"]}"#;
        fs::write(&path, old).unwrap();
        for _ in 0..2 {
            let (saved, problem) = Saved::load(path.clone());
            assert!(problem.is_none());
            let projects: Vec<_> =
                saved.projects.iter().map(|p| (p.id, p.name.as_str(), p.folder.as_str())).collect();
            assert_eq!(projects, [(1, "api", "/srv/api"), (2, "/", "/")]);
            assert_eq!(saved.commands[0].id, 3);
            let backup = path.with_extension("json.before-projects");
            assert_eq!(fs::read_to_string(backup).unwrap(), old);
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn close_unused_defaults_to_a_minute() {
        let path = file("unused");
        assert_eq!(Saved::load(path.clone()).0.close_unused_secs, 60);
        // Written before the setting existed.
        fs::write(&path, r#"{"commands": [], "folders": []}"#).unwrap();
        let (mut saved, _) = Saved::load(path.clone());
        assert_eq!(saved.close_unused_secs, 60);
        saved.set_close_unused(0).unwrap();
        assert_eq!(Saved::load(path.clone()).0.close_unused_secs, 0);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn moves() {
        let moved = |id, before| {
            let mut items = vec![1, 2, 3, 4];
            move_before(&mut items, id, before, |i| *i);
            items
        };
        assert_eq!(moved(1, Some(3)), [2, 1, 3, 4]);
        assert_eq!(moved(4, Some(1)), [4, 1, 2, 3]);
        assert_eq!(moved(2, None), [1, 3, 4, 2]);
        assert_eq!(moved(2, Some(2)), [1, 2, 3, 4]);
        assert_eq!(moved(9, Some(1)), [1, 2, 3, 4]);
        // Its neighbour was closed meanwhile.
        assert_eq!(moved(1, Some(9)), [2, 3, 4, 1]);
    }

    #[test]
    fn broken_file_is_kept() {
        let path = file("broken");
        fs::write(&path, "{ nope").unwrap();
        let (mut saved, problem) = Saved::load(path.clone());
        assert!(problem.is_some());
        saved.set_close_unused(0).unwrap();
        assert_eq!(fs::read_to_string(path.with_extension("json.broken")).unwrap(), "{ nope");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}

//! What is needed to open the same terminals again after a logout or a shutdown, kept in
//! ~/.local/share/covo/terminals: a list, and a file with the text of each.

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::fs;

use serde::{Deserialize, Serialize};

use crate::schedule::now;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Terminal {
    /// Names its file, too.
    pub id: u64,
    pub name: Option<String>,
    /// What names it otherwise, and what restart runs.
    pub command: Option<String>,
    /// To be written at the prompt: the user decides whether to run it again.
    pub running: Option<String>,
    pub folder: Option<PathBuf>,
    pub project: Option<u64>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct List {
    /// When it was written, in seconds since 1970.
    pub at: i64,
    pub selected: Option<u64>,
    pub terminals: Vec<Terminal>,
}

pub struct Store {
    dir: PathBuf,
    list: List,
    /// What each file has: changes with the terminal's output.
    texts: HashMap<u64, u64>,
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, list: List::default(), texts: HashMap::new() }
    }

    pub fn load(&self) -> List {
        fs::read(self.dir.join("list.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn text(&self, id: u64) -> Vec<u8> {
        fs::read(self.path(id)).unwrap_or_default()
    }

    /// Where a terminal was the last time.
    pub fn folder(&self, id: u64) -> Option<PathBuf> {
        self.list.terminals.iter().find(|t| t.id == id)?.folder.clone()
    }

    fn path(&self, id: u64) -> PathBuf {
        self.dir.join(format!("{id}.txt"))
    }

    /// Write what changed. For each terminal there is a number that changes with its text,
    /// or nothing if that must not be kept; `text` gives it.
    pub fn save(
        &mut self,
        selected: Option<u64>,
        terminals: Vec<(Terminal, Option<u64>)>,
        text: impl Fn(u64) -> Vec<u8>,
    ) -> io::Result<()> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.dir)?;
        let mut texts = HashMap::new();
        for (terminal, version) in &terminals {
            let Some(version) = *version else { continue };
            if self.texts.get(&terminal.id) != Some(&version) {
                write(&self.path(terminal.id), &text(terminal.id))?;
            }
            texts.insert(terminal.id, version);
        }
        let terminals: Vec<_> = terminals.into_iter().map(|t| t.0).collect();
        let new = texts != self.texts;
        if new || self.list.at == 0 || (selected, &terminals) != (self.list.selected, &self.list.terminals) {
            let list = List { at: now(), selected, terminals };
            write(&self.dir.join("list.json"), &serde_json::to_vec(&list)?)?;
            self.list = list;
            self.texts = texts;
            self.clean()?;
        }
        Ok(())
    }

    /// Delete the texts that no terminal has any more.
    fn clean(&self) -> io::Result<()> {
        for file in fs::read_dir(&self.dir)?.flatten() {
            let name = file.file_name();
            let id = name.to_str().and_then(|n| n.strip_suffix(".txt")?.parse().ok());
            if id.is_some_and(|id: u64| !self.texts.contains_key(&id)) {
                fs::remove_file(file.path())?;
            }
        }
        Ok(())
    }

    pub fn forget(&mut self) -> io::Result<()> {
        self.texts.clear();
        self.list = List::default();
        match self.clean().and_then(|()| fs::remove_file(self.dir.join("list.json"))) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// In one go: the computer may go off at any time.
fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let new = path.with_extension("new");
    let _ = fs::remove_file(&new);
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
    file.write_all(bytes)?;
    fs::rename(new, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn only_changes_are_written() {
        let dir = std::env::temp_dir().join(format!("covo-reopen-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut store = Store::new(dir.clone());
        let terminal = |id| Terminal { id, folder: Some("/tmp".into()), ..Default::default() };
        let asked = RefCell::new(Vec::new());
        let text = |id: u64| {
            asked.borrow_mut().push(id);
            format!("text {id}").into_bytes()
        };
        store.save(Some(2), vec![(terminal(1), Some(5)), (terminal(2), Some(5)), (terminal(3), None)], text).unwrap();
        assert_eq!(asked.take(), [1, 2]);
        store.save(Some(2), vec![(terminal(1), Some(5)), (terminal(2), Some(6)), (terminal(3), None)], text).unwrap();
        assert_eq!(asked.take(), [2]);

        let list = Store::new(dir.clone()).load();
        assert_eq!((list.selected, list.terminals.len()), (Some(2), 3));
        assert_eq!(store.text(1), b"text 1");
        // This one has something to hide.
        assert!(store.text(3).is_empty() && !dir.join("3.txt").exists());

        // One closed, one that must not be kept any more.
        store.save(None, vec![(terminal(2), None)], text).unwrap();
        assert!(!dir.join("1.txt").exists() && !dir.join("2.txt").exists());
        store.forget().unwrap();
        assert!(store.load().terminals.is_empty());
        store.forget().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }
}

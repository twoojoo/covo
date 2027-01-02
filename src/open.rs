//! Opens the files named in a terminal: in an editor at the right line when there is one
//! that can, otherwise as the file manager would.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use adw::prelude::*;
use gtk::{gio, glib};

use covo_core::find::Place;

pub fn open(place: &Place, window: Option<&gtk::Window>) {
    let path = &place.path;
    if path.is_dir() {
        return launch(path, window);
    }
    let kind = kind(path);
    let text = is_text(path, &kind);
    if !text {
        // Something to run rather than to look at: never start it from here.
        let runs = path.metadata().is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
        return if runs { reveal(path, window) } else { launch(path, window) };
    }
    // A page is for the browser, unless the program pointed at a line of it.
    if place.line.is_none() && (is_a(&kind, "text/html") || is_a(&kind, "image/svg+xml")) {
        return launch(path, window);
    }
    let Some(editor) = editor(&kind) else { return launch(path, window) };
    let context = window.map(|w| gtk::prelude::WidgetExt::display(w).app_launch_context());
    let exec = editor.commandline().map(|c| c.to_string_lossy().into_owned());
    let at_line = exec.and_then(|exec| command(&exec, place)).and_then(|command| {
        let name = editor.name();
        let flags = gio::AppInfoCreateFlags::SUPPORTS_STARTUP_NOTIFICATION;
        gio::AppInfo::create_from_commandline(command, Some(&name), flags).ok()
    });
    let started = match at_line {
        Some(app) => app.launch(&[], context.as_ref()),
        None => editor.launch(&[gio::File::for_path(path)], context.as_ref()),
    };
    if started.is_err() {
        launch(path, window);
    }
}

/// Show it in the file manager, selected.
pub fn reveal(path: &Path, window: Option<&gtk::Window>) {
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
    launcher.open_containing_folder(window, gio::Cancellable::NONE, report);
}

fn launch(path: &Path, window: Option<&gtk::Window>) {
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
    launcher.launch(window, gio::Cancellable::NONE, report);
}

fn report(result: Result<(), glib::Error>) {
    if let Err(error) = result {
        eprintln!("cannot open the file: {error}");
    }
}

fn kind(path: &Path) -> glib::GString {
    let attributes = gio::FILE_ATTRIBUTE_STANDARD_CONTENT_TYPE;
    let info = gio::File::for_path(path).query_info(
        attributes,
        gio::FileQueryInfoFlags::NONE,
        gio::Cancellable::NONE,
    );
    info.ok().and_then(|i| i.content_type()).unwrap_or_else(|| "application/octet-stream".into())
}

fn is_a(kind: &str, other: &str) -> bool {
    gio::content_type_is_a(kind, other)
}

fn is_text(path: &Path, kind: &str) -> bool {
    // Their names say otherwise to the system: a video, a translation.
    let typescript = path.extension().is_some_and(|e| e == "ts" || e == "mts" || e == "cts");
    is_a(kind, "text/plain") || (typescript && !is_a(kind, "video/mp2t"))
        || is_a(kind, "application/x-zerosize")
}

/// The app for this kind of file if it edits text, otherwise the one for plain text.
fn editor(kind: &str) -> Option<gio::AppInfo> {
    let plain = "text/plain";
    let edits = |app: &gio::AppInfo| {
        // These would need another terminal around them.
        let program = app.executable();
        let program = program.as_deref().and_then(|p| p.file_name()?.to_str());
        let terminal = ["vi", "vim", "nvim", "nano", "micro", "hx", "helix"];
        !program.is_some_and(|p| terminal.contains(&p)) && app.supported_types().iter().any(|t| t == plain)
    };
    gio::AppInfo::default_for_type(kind, false)
        .filter(edits)
        .or_else(|| gio::AppInfo::default_for_type(plain, false))
}

/// How to run an editor so that it goes to the line, for those that are known.
fn command(exec: &str, place: &Place) -> Option<String> {
    let line = place.line?;
    let column = place.column.unwrap_or(1);
    let path = place.path.to_str()?;
    let words = glib::shell_parse_argv(exec).ok()?;
    let words: Vec<_> = words.iter().map(|w| w.to_str()).collect::<Option<_>>()?;
    let program = Path::new(words.first()?).file_name()?.to_str()?;
    let arguments = match program {
        "code" | "code-insiders" | "code-oss" | "codium" | "cursor" | "windsurf" => {
            vec!["--goto".to_owned(), format!("{path}:{line}:{column}")]
        }
        "zed" | "zeditor" | "zed-editor" | "subl" | "sublime_text" => {
            vec![format!("{path}:{line}:{column}")]
        }
        "gedit" | "emacs" => {
            vec![format!("+{line}:{column}"), path.to_owned()]
        }
        "gvim" => vec![format!("+{line}"), path.to_owned()],
        "kate" | "kwrite" => {
            vec!["-l".into(), line.to_string(), "-c".into(), column.to_string(), path.to_owned()]
        }
        _ => return None,
    };
    let quote = |word: &str| glib::shell_quote(word).to_string_lossy().into_owned();
    let mut command: Vec<_> =
        words.iter().filter(|w| !w.starts_with('%')).map(|w| quote(w)).collect();
    // A percent sign has a meaning in these commands.
    command.extend(arguments.iter().map(|a| quote(a).replace('%', "%%")));
    Some(command.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editors_go_to_the_line() {
        let place = |line, column| Place { path: "/a b/c%d.rs".into(), line, column };
        let run = |exec: &str, line, column| command(exec, &place(line, column));
        assert_eq!(
            run("/usr/share/code/code %F", Some(12), Some(5)).unwrap(),
            "'/usr/share/code/code' '--goto' '/a b/c%%d.rs:12:5'"
        );
        assert_eq!(
            run("gedit %U", Some(12), None).unwrap(),
            "'gedit' '+12:1' '/a b/c%%d.rs'"
        );
        // Nowhere to go, or no idea how.
        assert_eq!(run("code %F", None, None), None);
        assert_eq!(run("flatpak run org.some.Editor @@ %F @@", Some(1), None), None);
    }
}

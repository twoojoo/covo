//! Tells whether a program is waiting for an answer, from how it uses the terminal
//! rather than from which program it is.

use std::fs;

/// Longest text shown in a notification.
const LONGEST: usize = 200;

/// What can be seen of a program that went quiet.
#[derive(Clone, Copy, Debug, Default)]
pub struct Quiet<'a> {
    /// The cursor's line, up to the cursor.
    pub line: &'a str,
    /// It takes the whole screen, like editors and pagers.
    pub full_screen: bool,
    /// The terminal hands over whole lines, as when nobody asks otherwise.
    pub by_line: bool,
    pub echo: bool,
    /// Some process is reading from the terminal right now.
    pub reading: bool,
}

/// The question it is waiting on, if any.
pub fn question(quiet: Quiet) -> Option<String> {
    let line = quiet.line.trim();
    if quiet.full_screen || line.is_empty() {
        return None;
    }
    let certain = quiet.by_line && (!quiet.echo || quiet.reading && !is_prompt(line));
    (certain || is_question(line)).then(|| clean(line)).flatten()
}

/// Shells and the like wait for orders all the time: that is not a question.
fn is_prompt(line: &str) -> bool {
    line.ends_with(['$', '#', '>', '%'])
}

/// For programs that read in their own way, or that we cannot look into (over ssh, or
/// run by root): only the text can tell.
fn is_question(line: &str) -> bool {
    let lower = line.to_lowercase();
    let end = lower.trim_end_matches([':', '?', ' ']);
    let asks = end.len() < lower.len();
    lower.ends_with('?')
        || has_choices(end)
        || asks && ["password", "passphrase", "passcode"].iter().any(|w| {
            // Not a log that mentions one much earlier.
            lower.rfind(w).is_some_and(|at| lower[at..].chars().count() < 80)
        })
        || lower.starts_with("press ") && ["key", "enter", "return"].iter().any(|w| lower.contains(w))
}

/// Ends with something like `[Y/n]` or `(yes/no)`.
fn has_choices(line: &str) -> bool {
    let open = match line.chars().last() {
        Some(']') => '[',
        Some(')') => '(',
        _ => return false,
    };
    let Some(start) = line.rfind(open) else { return false };
    // The last choice may have brackets of its own: (yes/no/[fingerprint]).
    let inside = &line[start + 1..line.len() - 1];
    let choices: Vec<_> = inside.split('/').collect();
    (2..=6).contains(&choices.len())
        && choices.iter().all(|c| {
            let word = c.trim_matches(['[', ']']);
            (1..=12).contains(&word.chars().count()) && word.chars().all(char::is_alphabetic)
        })
        // A path or a ratio in brackets is more than this.
        && choices.iter().any(|c| c.chars().count() <= 3)
}

/// The message of a program that asks for attention with an escape code: OSC 9 or 777.
pub fn message(sequence: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(sequence.strip_prefix(b"\x1b]")?);
    let text = text.trim_end_matches(['\x07', '\x1b']);
    if let Some(text) = text.strip_prefix("777;notify;") {
        let (title, body) = text.split_once(';').unwrap_or((text, ""));
        return clean(if body.trim().is_empty() { title } else { body });
    }
    let text = text.strip_prefix("9;")?;
    // With a number first it is something else: progress, the folder…
    let number = text.split(';').next().is_some_and(|n| n.parse::<u32>().is_ok());
    if number { None } else { clean(text) }
}

/// Programs choose this text, even remote ones.
pub fn clean(text: &str) -> Option<String> {
    // These are not seen, and may show the rest in another order.
    let hidden = |c: &char| {
        matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{61c}' | '\u{feff}')
    };
    let text: String = text.chars().filter(|c| !hidden(c)).map(|c| if c.is_control() { ' ' } else { c }).collect();
    let text = text.trim();
    if text.chars().count() > LONGEST {
        return Some(text.chars().take(LONGEST).chain(['…']).collect());
    }
    (!text.is_empty()).then(|| text.to_owned())
}

/// Whether some process of the group is reading from a terminal. False when it cannot be
/// known, as for programs run by root.
pub fn is_reading(group: i32) -> bool {
    let Ok(processes) = fs::read_dir("/proc") else { return false };
    processes
        .flatten()
        .filter_map(|p| p.file_name().to_str()?.parse::<i32>().ok())
        .any(|pid| group_of(pid) == Some(group) && reads_terminal(pid).unwrap_or(false))
}

fn group_of(pid: i32) -> Option<i32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name may contain anything, parentheses included.
    stat.rsplit_once(')')?.1.split_whitespace().nth(2)?.parse().ok()
}

fn reads_terminal(pid: i32) -> Option<bool> {
    let call = fs::read_to_string(format!("/proc/{pid}/syscall")).ok()?;
    let mut parts = call.split_whitespace();
    if parts.next()?.parse() != Ok(libc::SYS_read) {
        return Some(false);
    }
    let fd = i32::from_str_radix(parts.next()?.trim_start_matches("0x"), 16).ok()?;
    let file = fs::read_link(format!("/proc/{pid}/fd/{fd}")).ok()?;
    Some(file.starts_with("/dev/pts") || file.as_os_str() == "/dev/tty")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_by_text() {
        // As over ssh, where nothing else can be known.
        let asks = |line| question(Quiet { line, ..Default::default() }).is_some();
        for line in [
            "Do you want to continue? [Y/n] ",
            "Vuoi continuare? [S/n]",
            "Proceed ([y]/n)? ",
            "Are you sure you want to continue connecting (yes/no/[fingerprint])? ",
            "[sudo] password for user: ",
            "Password di utente:",
            "Enter passphrase for key '/home/user/.ssh/id_ed25519': ",
            "Overwrite (y/n):",
            "Sure? ",
            "Press any key to continue...",
        ] {
            assert!(asks(line), "{line}");
        }
        for line in [
            "",
            "user@host:~/dev$ ",
            ">>> ",
            "Compiling: ",
            " 50%",
            "[12/40]",
            "(src/main.rs)",
            "Downloading [####    ]",
            "password changed",
            "Listening on :3000",
            "INFO server started (http/2)",
        ] {
            assert!(!asks(line), "{line}");
        }
    }

    #[test]
    fn questions_by_behaviour() {
        let quiet = Quiet { line: "Name: ", by_line: true, echo: true, ..Default::default() };
        assert_eq!(question(quiet), None);
        assert_eq!(question(Quiet { reading: true, ..quiet }).as_deref(), Some("Name:"));
        assert_eq!(question(Quiet { echo: false, ..quiet }).as_deref(), Some("Name:"));
        assert_eq!(question(Quiet { reading: true, line: "sqlite> ", ..quiet }), None);
        // Like cat, waiting for text to copy.
        assert_eq!(question(Quiet { reading: true, line: "", ..quiet }), None);
        assert_eq!(question(Quiet { line: "Sure?", full_screen: true, ..quiet }), None);
        // A pager at the end of a page.
        assert_eq!(question(Quiet { reading: true, by_line: false, line: ":", ..quiet }), None);
    }

    #[test]
    fn messages() {
        let text = |s: &str| message(s.as_bytes());
        assert_eq!(text("\x1b]9;Needs you\x07").as_deref(), Some("Needs you"));
        assert_eq!(text("\x1b]777;notify;Agent;Your turn\x1b").as_deref(), Some("Your turn"));
        assert_eq!(text("\x1b]777;notify;Agent;").as_deref(), Some("Agent"));
        assert_eq!(text("\x1b]9;4;1;50\x07"), None);
        assert_eq!(text("\x1b]2;a title\x07"), None);
        assert_eq!(text("\x1b]9;a\nb\x07").as_deref(), Some("a b"));
        assert_eq!(text(&format!("\x1b]9;{}\x07", "x".repeat(999))).unwrap().chars().count(), 201);
    }
}

//! What programs say about themselves with OSC 7501, the Program Status Protocol:
//! https://www.superlogical.com/rex/docs/build/program-status (revision 0.4).

use crate::asking::clean;

/// From here to the terminator, the longest sequence worth reading.
const LONGEST: usize = 4096;
const MOST_RECORDS: usize = 256;
/// Longest texts, encoded and not.
const TITLE: (usize, usize) = (256, 192);
const MESSAGE: (usize, usize) = (2732, 2048);

/// What to answer to a program that asks whether we understand it.
pub const ANSWER: &str =
    "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

#[derive(Debug, PartialEq)]
pub enum Heard {
    /// Does this terminal understand the protocol?
    Query,
    Report(Report),
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
enum State {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

/// A program may have several of these, for parts of its work. The one of the whole has an
/// empty id.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Record {
    id: String,
    state: State,
    /// Why it is in this state, or what it needs.
    text: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Report(Change);

#[derive(Debug, PartialEq)]
enum Change {
    Put(Record),
    /// With those below it; everything if empty.
    Clear(String),
}

/// How the work ended, while the program goes on.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Outcome {
    pub failed: bool,
    pub text: Option<String>,
}

/// Read a sequence, given without its last byte. None if it is something else or invalid.
pub fn hear(sequence: &[u8]) -> Option<Heard> {
    let body = sequence.strip_prefix(b"\x1b]7501;")?;
    let body = body.strip_suffix(b"\x1b").unwrap_or(body);
    if sequence.len() >= LONGEST {
        return None;
    }
    let body = std::str::from_utf8(body).ok()?;
    if body.trim() == "?" {
        return Some(Heard::Query);
    }
    let (mut state, mut id, mut kind, mut title, mut message) = ("", "", "", "", "");
    for pair in body.split(':') {
        let Some((key, value)) = pair.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim());
        if key.len() > 16 {
            return None;
        }
        if !value.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b)) {
            continue;
        }
        match key {
            "state" => state = value,
            "id" if is_id(value) => id = value,
            "id" => return None,
            "kind" => kind = value,
            "title" => title = value,
            "msg" => message = value,
            _ => (),
        }
    }
    // Not shown, but a report is taken whole or not at all.
    decode(title, TITLE)?;
    let text = clean(&decode(message, MESSAGE)?);
    let state = match state {
        "idle" => State::Idle,
        "working" => State::Working,
        "done" => State::Done,
        "blocked" => State::Blocked,
        "error" => State::Error,
        "clear" => return Some(Heard::Report(Report(Change::Clear(id.to_owned())))),
        _ => return None,
    };
    let need = match kind {
        _ if state != State::Blocked => None,
        "permission" => Some("It asks for your permission"),
        "question" => Some("It has a question for you"),
        "auth" => Some("It needs you to sign in"),
        _ => Some("It cannot go on without you"),
    };
    let text = text.or(need.map(str::to_owned));
    Some(Heard::Report(Report(Change::Put(Record { id: id.to_owned(), state, text }))))
}

fn is_id(id: &str) -> bool {
    let segment = |s: &str| {
        (1..=32).contains(&s.len())
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
    };
    id.len() <= 128 && id.split('/').count() <= 8 && id.split('/').all(segment)
}

fn decode(text: &str, (encoded, decoded): (usize, usize)) -> Option<String> {
    if text.len() > encoded {
        return None;
    }
    let bytes = decode_base64(text).filter(|b| b.len() <= decoded)?;
    String::from_utf8(bytes).ok().filter(|t| !t.chars().any(char::is_control))
}

/// Padding is optional.
pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=');
    if text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 2);
    let (mut bits, mut count) = (0u32, 0);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | value as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

/// All that a terminal was told, the latest last.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Records(Vec<Record>);

impl Records {
    pub fn apply(&mut self, Report(change): Report) {
        match change {
            Change::Put(record) => {
                self.0.retain(|r| r.id != record.id);
                if self.0.len() == MOST_RECORDS {
                    self.0.remove(0);
                }
                self.0.push(record);
            }
            Change::Clear(id) => self.0.retain(|r| {
                let below = r.id.strip_prefix(&id).is_some_and(|rest| rest.starts_with('/'));
                !(id.is_empty() || r.id == id || below)
            }),
        }
    }

    /// The program ended: whatever it said it was doing, it is not any more.
    pub fn end(&mut self) {
        self.0.retain(|r| matches!(r.state, State::Done | State::Error));
    }

    pub fn reset(&mut self) {
        self.0.clear();
    }

    /// What some part of the work needs from the user.
    pub fn blocked(&self) -> Option<&str> {
        let blocked = self.0.iter().rfind(|r| r.state == State::Blocked)?;
        Some(blocked.text.as_deref().unwrap_or_default())
    }

    /// How the work ended, if it did. The record of the whole knows better than the parts.
    pub fn outcome(&self) -> Option<Outcome> {
        let ended = |r: &&Record| matches!(r.state, State::Done | State::Error);
        let record = match self.0.iter().find(|r| r.id.is_empty()) {
            Some(whole) => Some(whole).filter(ended),
            None if self.0.iter().any(|r| matches!(r.state, State::Working | State::Blocked)) => None,
            None => self.0.iter().rfind(ended),
        }?;
        Some(Outcome { failed: record.state == State::Error, text: record.text.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn records(reports: &[&str]) -> Records {
        let mut records = Records::default();
        for body in reports {
            if let Some(Heard::Report(report)) = hear(format!("\x1b]7501;{body}").as_bytes()) {
                records.apply(report);
            }
        }
        records
    }

    fn blocked(reports: &[&str]) -> Option<String> {
        records(reports).blocked().map(str::to_owned)
    }

    fn done(text: Option<&str>) -> Option<Outcome> {
        Some(Outcome { failed: false, text: text.map(str::to_owned) })
    }

    #[test]
    fn queries() {
        assert_eq!(hear(b"\x1b]7501;?"), Some(Heard::Query));
        assert_eq!(hear(b"\x1b]7501;?\x1b"), Some(Heard::Query));
        assert_eq!(hear(b"\x1b]7502;?"), None);
        assert_eq!(hear(b"\x1b]9;7501;?"), None);
    }

    #[test]
    fn what_claude_code_sends() {
        let ask = "state=blocked:app=claude-code:kind=permission:msg=QXBwcm92ZSBCYXNo";
        assert_eq!(blocked(&[ask]).as_deref(), Some("Approve Bash"));
        assert_eq!(blocked(&[ask, "state=working:app=claude-code"]), None);
        let end = "state=done:app=claude-code";
        assert_eq!(records(&[ask, end]).outcome(), done(None));
        assert_eq!(records(&[end, "state=idle:app=claude-code"]).outcome(), None);
        assert_eq!(records(&[end, "state=clear"]).0, []);
    }

    #[test]
    fn odd_reports() {
        // Skipped, ignored or taken as missing.
        for body in [
            "state=blocked:kind=auth",
            " state = blocked : kind = auth ",
            "state=done:state=blocked:kind=auth",
            "state=blocked:kind=auth:new=1:junk:=:x=\u{e9}",
            "state=blocked:kind=auth\x1b",
        ] {
            assert_eq!(blocked(&[body]).as_deref(), Some("It needs you to sign in"), "{body}");
        }
        assert_eq!(blocked(&["state=blocked:kind=new"]).as_deref(), Some("It cannot go on without you"));
        // Refused, leaving what was there.
        let long = |n: usize| format!("state=done:msg={}", "QUFB".repeat(n));
        for body in [
            "",
            "kind=auth",
            "state=",
            "state=new",
            "state=done:id=",
            "state=done:id=a//b",
            "state=done:id=1/2/3/4/5/6/7/8/9",
            "state=done:msg=A",
            "state=done:msg=QQpC",     // A, new line, B
            "state=done:msg=G1sybQ==", // An escape code
            "state=done:msg=wpw=",     // The same in one character
            "state=done:msg=/w==",
            "state=done:title=QQpC",
            &long(684),
            &format!("state=done:{}=1", "k".repeat(17)),
            &format!("state=done:x={}", "y".repeat(5000)),
        ] {
            assert!(blocked(&["state=blocked", body]).is_some(), "{body}");
        }
        assert_eq!(records(&[&long(682)]).outcome().unwrap().text.unwrap().chars().count(), 201);
        // "A", an override of the text direction, "B".
        assert_eq!(records(&["state=done:msg=QeKArkI="]).outcome(), done(Some("AB")));
    }

    #[test]
    fn parts() {
        assert_eq!(records(&["state=done", "state=working:id=a"]).outcome(), done(None));
        assert_eq!(records(&["state=working", "state=done:id=a"]).outcome(), None);
        assert_eq!(records(&["state=working:id=b", "state=done:id=a"]).outcome(), None);
        assert_eq!(records(&["state=done:id=b", "state=done:id=a"]).outcome(), done(None));
        assert!(blocked(&["state=working", "state=blocked:id=a/b", "state=done:id=c"]).is_some());
        let clear = |id: &str| {
            let clear = format!("state=clear:id={id}");
            records(&["state=done:id=a", "state=done:id=a/b", "state=done:id=ab", &clear]).0.len()
        };
        assert_eq!((clear("a"), clear("a/b"), clear("x")), (1, 2, 3));
        let many: Vec<_> = (0..300).map(|n| format!("state=done:id={n}")).collect();
        let many: Vec<_> = many.iter().map(String::as_str).collect();
        let many = records(&many);
        assert_eq!((many.0.len(), many.0[0].id.as_str()), (256, "44"));
    }

    #[test]
    fn end_of_the_program() {
        let mut left = records(&["state=blocked", "state=error:id=a", "state=working:id=b"]);
        left.end();
        assert_eq!(left.blocked(), None);
        assert_eq!(left.outcome(), Some(Outcome { failed: true, text: None }));
        left.reset();
        assert_eq!(left.outcome(), None);
    }
}

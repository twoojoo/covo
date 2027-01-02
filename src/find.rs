//! Finding text, links and names of files in what a terminal shows.

use std::ops::Range;
use std::path::{Path, PathBuf};

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Boundary, Column, Direction, Line, Point};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};

/// Lines looked at beyond the edges, for text that wraps across them.
const MARGIN: i32 = 100;
const LINK: &str = r#"(?i:https?://|mailto:)[^\x00-\x20\x7f-\x{a0}<>"`{}|\\^⟨⟩]+"#;

/// What may be the name of a file: no spaces, quotes or lines of tables and trees.
const NAME: &str = r#"[^\x00-\x20\x7f-\x{a0}"'`<>|\x{2500}-\x{259f}]+"#;

/// Cells shown before a match and after it starts.
const BEFORE: usize = 40;
const AFTER: usize = 200;

/// Part of a line: its number, first column and the one after the last.
pub type Span = (i32, usize, usize);

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub uri: String,
    pub spans: Vec<Span>,
    /// The text is whatever the program chose, so it may lie about the address.
    pub disguised: bool,
    /// It is a file, not an address.
    pub file: Option<Place>,
}

/// A file or a folder, and where to look in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub path: PathBuf,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

/// Look for the text as it is. Alacritty ignores case unless there are capitals.
pub fn text(query: &str) -> Option<RegexSearch> {
    if query.is_empty() {
        return None;
    }
    let mut pattern = String::new();
    for c in query.chars() {
        if r"\.+*?()|[]{}^$#&-~".contains(c) {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    RegexSearch::new(&pattern).ok()
}

pub fn links() -> RegexSearch {
    RegexSearch::new(LINK).expect("the pattern is valid")
}

pub fn names() -> RegexSearch {
    RegexSearch::new(NAME).expect("the pattern is valid")
}

/// Everything that matches on the visible lines.
pub fn visible<T>(term: &Term<T>, regex: &mut RegexSearch) -> Vec<Match> {
    let top = Line(-(term.grid().display_offset() as i32));
    let bottom = top + term.screen_lines() - 1;
    let mut start = term.line_search_left(Point::new(top, Column(0)));
    start.line = start.line.max(top - MARGIN);
    let mut end = term.line_search_right(Point::new(bottom, Column(0)));
    end.line = end.line.min(bottom + MARGIN);
    RegexIter::new(start, end, Direction::Right, term, regex)
        .skip_while(|m| m.end().line < top)
        .take_while(|m| m.start().line <= bottom)
        .collect()
}

/// The first match of each line that has any, history included, from the newest line. Lines
/// that wrap count as one.
pub fn lines<T>(term: &Term<T>, regex: &mut RegexSearch) -> Vec<Match> {
    let start = Point::new(term.topmost_line(), Column(0));
    let end = Point::new(term.bottommost_line(), term.last_column());
    let mut found = Vec::new();
    let mut line_end = None;
    for m in RegexIter::new(start, end, Direction::Right, term, regex) {
        if line_end.is_none_or(|end| *m.start() > end) {
            line_end = Some(term.line_search_right(*m.start()));
            found.push(m);
        }
    }
    found.reverse();
    found
}

/// The text around a match, on its line, and where the match is in it.
pub fn excerpt<T>(term: &Term<T>, found: &Match) -> (String, Range<usize>) {
    let (start, end) = (*found.start(), *found.end());
    let first = term.line_search_left(start).max(start.sub(term, Boundary::Grid, BEFORE));
    let last = term.line_search_right(end).min(start.add(term, Boundary::Grid, AFTER));
    let text = |from, to| {
        let text = term.bounds_to_string(from, to);
        text.replace(|c: char| c.is_control(), " ")
    };
    let mut line = String::new();
    if first < start {
        line.push_str(text(first, start.sub(term, Boundary::Grid, 1)).trim_start());
    }
    let from = line.len();
    line.push_str(&text(start, end));
    let to = line.len();
    if last > end {
        line.push_str(text(end.add(term, Boundary::Grid, 1), last).trim_end());
    }
    (line, from..to)
}

/// The parts of each line between two points, both included.
pub fn spans<T>(term: &Term<T>, start: Point, end: Point) -> Vec<Span> {
    let end = term.expand_wide(end, Direction::Right);
    (start.line.0..=end.line.0)
        .map(|line| {
            let from = if line == start.line.0 { start.column.0 } else { 0 };
            let to = if line == end.line.0 { end.column.0 + 1 } else { term.columns() };
            (line, from, to)
        })
        .collect()
}

/// The link shown at a point, if it is safe to open.
pub fn link_at<T>(term: &Term<T>, point: Point, regex: &mut RegexSearch) -> Option<Link> {
    if let Some(link) = term.grid()[point].hyperlink() {
        if !is_safe(link.uri()) {
            return None;
        }
        let mut spans: Vec<Span> = Vec::new();
        for cell in term.grid().display_iter() {
            let (line, col) = (cell.point.line.0, cell.point.column.0);
            if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
                || cell.hyperlink().as_ref() != Some(&link)
            {
                continue;
            }
            match spans.last_mut() {
                Some((l, _, to)) if *l == line && *to == col => *to += 1,
                _ => spans.push((line, col, col + 1)),
            }
        }
        return Some(Link { uri: link.uri().to_owned(), spans, disguised: true, file: None });
    }

    let found = visible(term, regex).into_iter().find(|m| m.contains(&point))?;
    let text = term.bounds_to_string(*found.start(), *found.end());
    let uri = trim(&text);
    // Every character left out takes one column: they are all ASCII.
    let extra = text.len() - uri.len();
    let end = found.end().sub(term, Boundary::Grid, extra);
    let shown = (*found.start()..=end).contains(&point) && is_safe(uri);
    shown.then(|| Link {
        uri: uri.to_owned(),
        spans: spans(term, *found.start(), end),
        disguised: false,
        file: None,
    })
}

/// The file named at a point. `exists` tells where a name leads, if anywhere.
pub fn file_at<T>(
    term: &Term<T>,
    point: Point,
    regex: &mut RegexSearch,
    exists: impl Fn(&str) -> Option<PathBuf>,
) -> Option<Link> {
    let found = visible(term, regex).into_iter().find(|m| m.contains(&point))?;
    let text = term.bounds_to_string(*found.start(), *found.end());
    let (from, to, mut place) = named(&text, exists)?;
    if place.line.is_none() && to == text.len() {
        // As Python does: File "a.py", line 12
        let rest = term.bounds_to_string(*found.end(), term.line_search_right(*found.end()));
        let number = rest.split_once("\", line ").filter(|(name, _)| text.ends_with(name));
        place.line = number.and_then(|(_, n)| digits(n)).map(|(n, _)| n);
    }
    // Every character left out before it takes one column: see `named`.
    let start = found.start().add(term, Boundary::Grid, from);
    let mut end = start;
    for _ in text[from..to].chars().skip(1) {
        let wide = term.grid()[end].flags.contains(Flags::WIDE_CHAR);
        end = end.add(term, Boundary::Grid, 1 + usize::from(wide));
        if term.grid()[end].flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
            end = end.add(term, Boundary::Grid, 1);
        }
    }
    let end = end.min(*found.end());
    (start..=end).contains(&point).then(|| Link {
        uri: text[from..to].to_owned(),
        spans: spans(term, start, end),
        disguised: false,
        file: Some(place),
    })
}

/// Where a file's name is in a word, with its line and column: "(src/a.rs:12:5)." Only ASCII
/// is left out before it.
fn named(
    word: &str,
    exists: impl Fn(&str) -> Option<PathBuf>,
) -> Option<(usize, usize, Place)> {
    let mut starts = vec![0];
    let opening = word.len() - word.trim_start_matches(['(', '[', '{', '@', ',', ':']).len();
    starts.push(opening);
    // --config=a.json
    starts.extend(word.find('=').filter(|at| word[..*at].is_ascii()).map(|at| at + 1));
    // As git and Node write them.
    for prefix in ["a/", "b/", "file://"] {
        if word[opening..].starts_with(prefix) {
            starts.push(opening + prefix.len());
        }
    }
    starts.dedup();
    for from in starts {
        let whole = &word[from..];
        let trimmed = trim(whole).trim_end_matches(['}', ']', ')']);
        let plain = |text: &str| {
            // Dots and slashes alone are hardly ever meant as folders.
            let meant = text.chars().any(|c| !matches!(c, '.' | '/' | '~' | '*' | '-'));
            exists(text).filter(|_| meant)
        };
        for text in [whole, trim(whole), trimmed] {
            if let Some(path) = plain(text) {
                return Some((from, from + text.len(), Place { path, line: None, column: None }));
            }
        }
        // "a.rs:12:5", "a.rs:12:text", "a.rs:text", "a.ts(12,5)"
        for (at, mark) in whole.match_indices([':', '(']).take(8) {
            let Some(path) = plain(&whole[..at]) else { continue };
            let after = &whole[at + 1..];
            let mut place = Place { path, line: None, column: None };
            let mut to = at;
            if let Some((line, length)) = digits(after) {
                place.line = Some(line);
                to = at + 1 + length;
                let between = if mark == ":" { ':' } else { ',' };
                if let Some((column, more)) = whole[to..].strip_prefix(between).and_then(digits) {
                    place.column = Some(column);
                    to += 1 + more;
                }
                if mark == "(" && whole[to..].starts_with(')') {
                    to += 1;
                }
            }
            return Some((from, from + to, place));
        }
    }
    None
}

/// The number at the start, and how long it is.
fn digits(text: &str) -> Option<(u32, usize)> {
    let length = text.bytes().take_while(u8::is_ascii_digit).count();
    Some((text[..length].parse().ok().filter(|n| *n > 0)?, length))
}

/// Look for a file as a program in one of these folders would name it.
pub fn exists(name: &str, folders: &[PathBuf]) -> Option<PathBuf> {
    let name = match name.strip_prefix("~/") {
        Some(rest) => Path::new(&std::env::var_os("HOME")?).join(rest),
        None => PathBuf::from(name),
    };
    let found = if name.is_absolute() {
        Some(name).filter(|n| n.exists())
    } else {
        folders.iter().map(|f| f.join(&name)).find(|p| p.exists())
    };
    // Without "..", for who opens it.
    found.and_then(|f| std::path::absolute(f).ok())
}

/// Leave out what belongs to the sentence around: "(see http://a.b)."
fn trim(mut text: &str) -> &str {
    loop {
        let Some(last) = text.chars().last() else { return text };
        let unpaired = |open: char, close: char| {
            last == close && text.matches(close).count() > text.matches(open).count()
        };
        if ".,;:!?'*".contains(last) || unpaired('(', ')') || unpaired('[', ']') {
            text = &text[..text.len() - 1];
        } else {
            return text;
        }
    }
}

/// Programs can print anything, so only addresses that a browser or a mail app opens.
pub fn is_safe(uri: &str) -> bool {
    let allowed = |scheme: &str| {
        uri.get(..scheme.len()).is_some_and(|s| s.eq_ignore_ascii_case(scheme))
            && uri.len() > scheme.len()
    };
    ["http://", "https://", "mailto:"].iter().any(|s| allowed(s))
        && !uri.chars().any(|c| c.is_control() || c.is_whitespace())
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::Processor;
    use crate::proto::Size;

    use super::*;

    fn term(text: &str) -> Term<VoidListener> {
        let mut term = Term::new(Config::default(), &Size { cols: 20, lines: 5 }, VoidListener);
        Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new()
            .advance(&mut term, text.as_bytes());
        term
    }

    fn found(screen: &str, query: &str) -> Vec<Vec<Span>> {
        let term = term(screen);
        let mut regex = text(query).unwrap();
        visible(&term, &mut regex).iter().map(|m| spans(&term, *m.start(), *m.end())).collect()
    }

    fn link(screen: &str, line: i32, col: usize) -> Option<Link> {
        link_at(&term(screen), Point::new(Line(line), Column(col)), &mut links())
    }

    #[test]
    fn plain_text() {
        assert_eq!(found("Error error\r\nx", "error"), [[(0, 0, 5)], [(0, 6, 11)]]);
        assert_eq!(found("Error error\r\nx", "Error"), [[(0, 0, 5)]]);
        // Nothing has a special meaning.
        for query in [r"a.b*[c](d)\{e}|^$", "#&-~<>\"'/ %", r"\<", "(?i)"] {
            assert_eq!(found(query, query).len(), 1, "{query}");
        }
        assert_eq!(found("abc", "a.c").len(), 0);
        // Wrapped, and with wide characters.
        assert_eq!(found("aaaaaaaaaaaaaaaaaabcde", "bcde"), [[(0, 18, 20), (1, 0, 2)]]);
        assert_eq!(found("a你好b", "你好"), [[(0, 1, 5)]]);
        assert!(text("").is_none());
    }

    #[test]
    fn lines_with_a_text() {
        let found = |screen: &str, query: &str| {
            let term = term(screen);
            let found = lines(&term, &mut text(query).unwrap());
            let excerpts = found.iter().map(|m| excerpt(&term, m));
            excerpts.map(|(line, at)| (line[at].to_owned(), line)).collect::<Vec<_>>()
        };
        let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        // From the newest, one for each line, also out of view.
        let screen = "an error, Error\r\nx\r\ny\r\nz\r\n\r\n\r\n  error 2  \r\nend";
        assert_eq!(found(screen, "error"), [pair("error", "error 2"), pair("error", "an error, Error")]);
        // Wrapped, with wide characters, spaces at the edges, and at the very start and end.
        assert_eq!(found("one two three four five six", "four f"), [pair("four f", "one two three four five six")]);
        assert_eq!(found("one two three four five six", "one"), [pair("one", "one two three four five six")]);
        assert_eq!(found("one two three four five six", "six"), [pair("six", "one two three four five six")]);
        assert_eq!(found("a你好b", "好"), [pair("好", "a你好b")]);
        assert_eq!(found("a\tb", "b"), [pair("b", "a b")]);
        // Only what is around, when the line is very long.
        let long = format!("{}needle{}", "a".repeat(70), "b".repeat(300));
        let (_, line) = found(&long, "needle").remove(0);
        assert!(line.starts_with(&format!("{}needle", "a".repeat(40))), "{line}");
        assert!(line.len() < 260, "{}", line.len());
        assert!(found("abc", "x").is_empty());
    }

    #[test]
    fn plain_links() {
        let at = |screen, line, col| link(screen, line, col).map(|l| (l.uri, l.spans));
        let uri = |s: &str| s.to_owned();
        assert_eq!(at("(http://a.b/c).", 0, 3), Some((uri("http://a.b/c"), vec![(0, 1, 13)])));
        assert_eq!(at("(http://a.b/c).", 0, 13), None);
        assert_eq!(at("(http://a.b/c).", 0, 0), None);
        assert_eq!(at("http://a.b/c_(d)", 0, 0).unwrap().0, "http://a.b/c_(d)");
        let wrapped = at("xx https://example.com/abcdef?g=1 y", 1, 2).unwrap();
        assert_eq!(wrapped, (uri("https://example.com/abcdef?g=1"), vec![(0, 3, 20), (1, 0, 13)]));
        assert_eq!(at("file:///etc/passwd", 0, 3), None);
        assert_eq!(at("http://", 0, 3), None);
    }

    #[test]
    fn files() {
        let there = ["src/a.rs", "a.py", "x", "/etc/hosts", "c.ts", "odd:1", "è.rs", "src"];
        let exists = |name: &str| there.contains(&name).then(|| PathBuf::from(name));
        let place = |path: &str, line, column| Place { path: path.into(), line, column };
        let word = |text: &str| named(text, exists).map(|(from, to, p)| (text[from..to].to_owned(), p));
        for (text, shown, line, column) in [
            ("src/a.rs", "src/a.rs", None, None),
            ("src/a.rs:12:5", "src/a.rs:12:5", Some(12), Some(5)),
            ("(src/a.rs:12).", "src/a.rs:12", Some(12), None),
            ("src/a.rs:12:let", "src/a.rs:12", Some(12), None),
            ("src/a.rs:let", "src/a.rs", None, None),
            ("--file=src/a.rs,", "src/a.rs", None, None),
            ("b/src/a.rs", "src/a.rs", None, None),
            ("file:///etc/hosts:3:1", "/etc/hosts:3:1", Some(3), Some(1)),
            ("c.ts(4,7):", "c.ts(4,7)", Some(4), Some(7)),
            ("odd:1", "odd:1", None, None),
            ("[è.rs:2]", "è.rs:2", Some(2), None),
        ] {
            let path = there.iter().filter(|t| shown.starts_with(**t)).max_by_key(|t| t.len()).unwrap();
            assert_eq!(word(text), Some((shown.to_owned(), place(path, line, column))), "{text}");
        }
        for text in ["no.rs", "..", "/", "//", "=", ":", "no.rs:12", "12:30"] {
            assert_eq!(word(text), None, "{text}");
        }

        let at = |screen: &str, line, col| {
            let term = term(screen);
            let point = Point::new(Line(line), Column(col));
            file_at(&term, point, &mut names(), exists).map(|l| (l.spans, l.file.unwrap()))
        };
        // Wrapped, and only on the name.
        let found = at("at is (src/a.rs:123:4) b", 1, 0);
        assert_eq!(found, Some((vec![(0, 7, 20), (1, 0, 1)], place("src/a.rs", Some(123), Some(4)))));
        assert_eq!(at("at is (src/a.rs:123:4) b", 0, 6), None);
        assert_eq!(at("x:12:let", 0, 6), None);
        assert_eq!(at("x:你", 0, 0), Some((vec![(0, 0, 1)], place("x", None, None))));
        assert_eq!(at("\"a.py\", line 31, in", 0, 2), Some((vec![(0, 1, 5)], place("a.py", Some(31), None))));
    }

    #[test]
    fn hyperlinks() {
        let osc = |uri: &str| format!("a \x1b]8;;{uri}\x1b\\here\x1b]8;;\x1b\\ b");
        let link = |uri: &str, col| link(&osc(uri), 0, col);
        let found = link("https://a.b", 3).unwrap();
        assert_eq!((found.uri.as_str(), found.spans, found.disguised), ("https://a.b", vec![(0, 2, 6)], true));
        assert_eq!(link("https://a.b", 7), None);
        for uri in ["file:///etc/passwd", "javascript:alert(1)", "ssh://a", "https://"] {
            assert_eq!(link(uri, 3), None, "{uri}");
        }
    }
}

//! Finding text and links in what a terminal shows.

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Direction, Line, Point};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};

/// Lines looked at beyond the edges, for text that wraps across them.
const MARGIN: i32 = 100;
const LINK: &str = r#"(?i:https?://|mailto:)[^\x00-\x20\x7f-\x{a0}<>"`{}|\\^⟨⟩]+"#;

/// Part of a line: its number, first column and the one after the last.
pub type Span = (i32, usize, usize);

#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub uri: String,
    pub spans: Vec<Span>,
    /// The text is whatever the program chose, so it may lie about the address.
    pub disguised: bool,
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
        return Some(Link { uri: link.uri().to_owned(), spans, disguised: true });
    }

    let found = visible(term, regex).into_iter().find(|m| m.contains(&point))?;
    let text = term.bounds_to_string(*found.start(), *found.end());
    let uri = trim(&text);
    // Every character left out takes one column: they are all ASCII.
    let extra = text.len() - uri.len();
    let end = found.end().sub(term, alacritty_terminal::index::Boundary::Grid, extra);
    let shown = (*found.start()..=end).contains(&point) && is_safe(uri);
    shown.then(|| Link {
        uri: uri.to_owned(),
        spans: spans(term, *found.start(), end),
        disguised: false,
    })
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
    use covo_core::proto::Size;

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

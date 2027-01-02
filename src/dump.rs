//! Turns a terminal's contents back into escape codes, so that another terminal of
//! the same size that reads them ends up in the same state.

use std::borrow::Cow;
use std::fmt::Write;

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Cursor, Dimensions};
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{
    CharsetIndex, Color, CursorShape, Handler, NamedColor, NamedPrivateMode, StandardCharset,
};

/// The terminal is put back as it was, except for a selection.
pub fn dump<T: EventListener>(term: &mut Term<T>) -> Vec<u8> {
    let mut out = String::new();
    let mode = *term.mode();

    dump_colors(term, &mut out);
    if mode.contains(TermMode::ALT_SCREEN) {
        // The main screen can only be read by going back to it, which erases the other.
        let alternate = term.grid().clone();
        term.swap_alt();
        dump_screen(term, &mut out);
        dump_cursor(term, &term.grid().cursor, 0, &mut out);
        term.swap_alt();
        *term.grid_mut() = alternate;
        out.push_str("\x1b[?1049h\x1b(B\x1b)B\x1b[0m\x1b[2J\x1b[H");
    }
    dump_screen(term, &mut out);
    dump_tabs(term, &mut out);

    let (top, bottom) = scroll_region(term);
    if (top, bottom) != (0, term.screen_lines() - 1) {
        // A region of one line is refused, unless it is cut to that by the last line.
        let end = if bottom == term.screen_lines() - 1 { bottom + 2 } else { bottom + 1 };
        let _ = write!(out, "\x1b[{};{end}r", top + 1);
    }
    dump_cursor(term, &term.grid().saved_cursor, 0, &mut out);
    out.push_str("\x1b7");

    let set = |out: &mut String, flag: TermMode, on: &str, off: &str| {
        let default = TermMode::default().contains(flag);
        if mode.contains(flag) != default {
            out.push_str(if default { off } else { on });
        }
    };
    set(&mut out, TermMode::SHOW_CURSOR, "", "\x1b[?25l");
    set(&mut out, TermMode::APP_CURSOR, "\x1b[?1h", "");
    set(&mut out, TermMode::APP_KEYPAD, "\x1b=", "");
    set(&mut out, TermMode::MOUSE_REPORT_CLICK, "\x1b[?1000h", "");
    set(&mut out, TermMode::MOUSE_DRAG, "\x1b[?1002h", "");
    set(&mut out, TermMode::MOUSE_MOTION, "\x1b[?1003h", "");
    set(&mut out, TermMode::FOCUS_IN_OUT, "\x1b[?1004h", "");
    set(&mut out, TermMode::UTF8_MOUSE, "\x1b[?1005h", "");
    set(&mut out, TermMode::SGR_MOUSE, "\x1b[?1006h", "");
    set(&mut out, TermMode::ALTERNATE_SCROLL, "", "\x1b[?1007l");
    set(&mut out, TermMode::URGENCY_HINTS, "", "\x1b[?1042l");
    set(&mut out, TermMode::BRACKETED_PASTE, "\x1b[?2004h", "");
    let style = term.cursor_style();
    let shape = match style.shape {
        CursorShape::Underline => 4,
        CursorShape::Beam => 6,
        _ => 2,
    };
    let _ = write!(out, "\x1b[{} q", shape - style.blinking as u8);

    // In origin mode lines count from the top of the scroll region. A cursor outside of
    // it, possible but very unusual, ends up on its edge.
    let mut first = 0;
    if mode.contains(TermMode::ORIGIN) {
        out.push_str("\x1b[?6h");
        first = top as i32;
    }
    dump_cursor(term, &term.grid().cursor, first, &mut out);
    // These change how the codes above work, so they come last.
    set(&mut out, TermMode::LINE_WRAP, "", "\x1b[?7l");
    set(&mut out, TermMode::INSERT, "\x1b[4h", "");
    set(&mut out, TermMode::LINE_FEED_NEW_LINE, "\x1b[20h", "");
    out.into_bytes()
}

/// Longest text worth keeping for the next time.
const KEPT: usize = 256 << 10;

/// Only what was printed on the main screen, without modes: a new shell goes on below it.
pub fn contents<T: EventListener>(term: &mut Term<T>) -> Vec<u8> {
    let mut out = String::new();
    if term.mode().contains(TermMode::ALT_SCREEN) {
        let alternate = term.grid().clone();
        term.swap_alt();
        dump_screen(term, &mut out);
        term.swap_alt();
        *term.grid_mut() = alternate;
    } else {
        dump_screen(term, &mut out);
    }
    let mut text = out.as_str();
    while let Some(rest) = ["\r\n", "\x1b[0m"].iter().find_map(|end| text.strip_suffix(end)) {
        text = rest;
    }
    // At the end of a line nothing is left of its colours.
    let extra = text.len().saturating_sub(KEPT);
    let from = match extra {
        0 => 0,
        _ => text.as_bytes()[extra..].windows(2).position(|w| w == b"\r\n").map_or(text.len(), |at| extra + at + 2),
    };
    text.as_bytes()[from..].to_vec()
}

/// History and visible lines of the current screen, from an empty one.
fn dump_screen<T: EventListener>(term: &Term<T>, out: &mut String) {
    let grid = term.grid();
    let mut pen = Pen::default();
    let last = term.last_column();
    let bottom = term.bottommost_line();
    let mut line = term.topmost_line();
    // Whether the previous line goes on in this one.
    let mut wrapped = false;
    while line <= bottom {
        let row = &grid[line];
        let wraps = row[last].flags.contains(Flags::WRAPLINE) && line < bottom;
        let end = if wraps {
            last.0 + 1
        } else {
            let used = (0..=last.0).rev().find(|&c| !is_blank(&row[Column(c)]));
            // Something must be printed for the previous line to wrap.
            used.map_or(0, |c| c + 1).max(wrapped as usize)
        };
        let next = (line < bottom).then(|| &grid[line + 1usize][..]);
        for column in 0..end {
            if let Some(cell) = printable(&row[..], column, next) {
                pen.print(&cell, out);
                // Wrapping may have scrolled in a line filled with this background.
                let wide = cell.flags.contains(Flags::WIDE_CHAR) as usize;
                let colored = pen.bg != Color::Named(NamedColor::Background);
                if wrapped && column == 0 && colored && wide < last.0 {
                    pen.reset(out);
                    out.push_str("\x1b[K");
                }
            }
        }
        if !wraps && line < bottom {
            // New lines take the current background.
            pen.reset(out);
            out.push_str("\r\n");
        }
        wrapped = wraps;
        line += 1usize;
    }
    pen.reset(out);
}

/// What to print for a cell: nothing for the second half of a wide character, which
/// comes with the first. Halves left alone by a deletion become spaces. `next` is the
/// following line.
fn printable<'a>(row: &'a [Cell], column: usize, next: Option<&[Cell]>) -> Option<Cow<'a, Cell>> {
    let cell = &row[column];
    let has = |cell: Option<&Cell>, flag| cell.is_some_and(|c| c.flags.contains(flag));
    let whole = if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
        if column > 0 && has(row.get(column - 1), Flags::WIDE_CHAR) {
            return None;
        }
        false
    } else if cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
        let wraps = cell.flags.contains(Flags::WRAPLINE);
        let wide = next.is_some_and(|next| {
            has(next.first(), Flags::WIDE_CHAR) && has(next.get(1), Flags::WIDE_CHAR_SPACER)
        });
        if column + 1 == row.len() && wraps && wide {
            return None;
        }
        false
    } else if cell.flags.contains(Flags::WIDE_CHAR) {
        has(row.get(column + 1), Flags::WIDE_CHAR_SPACER)
    } else {
        true
    };
    if whole {
        return Some(Cow::Borrowed(cell));
    }
    let mut space = cell.clone();
    space.clear_wide();
    space.c = ' ';
    space.flags -=
        Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
    Some(Cow::Owned(space))
}

fn is_blank(cell: &Cell) -> bool {
    matches!(cell.c, ' ' | '\t')
        && cell.bg == Color::Named(NamedColor::Background)
        && cell.zerowidth().unwrap_or_default().is_empty()
        && cell.hyperlink().is_none()
        && !cell.flags.intersects(
            Flags::INVERSE
                | Flags::ALL_UNDERLINES
                | Flags::STRIKEOUT
                | Flags::WIDE_CHAR
                | Flags::WIDE_CHAR_SPACER,
        )
}

/// Position and drawing attributes. Lines are numbered from `first`.
fn dump_cursor<T: EventListener>(
    term: &Term<T>,
    cursor: &Cursor<Cell>,
    first: i32,
    out: &mut String,
) {
    let grid = term.grid();
    let mut point = cursor.point;
    // A saved cursor may be from before the terminal shrank.
    point.line = point.line.clamp(Line(0), term.bottommost_line());
    point.column = point.column.min(term.last_column());
    let mut pen = Pen::default();
    // Whatever another cursor left behind.
    pen.reset(out);
    out.push_str("\x1b(B\x1b)B");
    let mut go = |point: Point| {
        let _ = write!(out, "\x1b[{};{}H", (point.line.0 - first).max(0) + 1, point.column.0 + 1);
    };
    if cursor.input_needs_wrap && point.column == term.last_column() {
        // Only printing in the last column leaves the cursor past it.
        let mut from = point;
        if printable(&grid[point.line][..], point.column.0, None).is_none() {
            from.column -= 1;
        }
        go(from);
        if let Some(cell) = printable(&grid[from.line][..], from.column.0, None) {
            pen.print(&cell, out);
        }
    } else {
        go(point);
    }
    pen.reset(out);
    pen.apply(&cursor.template, out);
    for (index, code) in [(CharsetIndex::G0, '('), (CharsetIndex::G1, ')')] {
        let set = match cursor.charsets[index] {
            StandardCharset::Ascii => 'B',
            StandardCharset::SpecialCharacterAndLineDrawing => '0',
        };
        let _ = write!(out, "\x1b{code}{set}");
    }
}

/// The engine does not tell, but in origin mode the cursor cannot leave the region.
fn scroll_region<T: EventListener>(term: &mut Term<T>) -> (usize, usize) {
    let cursor = term.grid().cursor.clone();
    let origin = term.mode().contains(TermMode::ORIGIN);
    term.set_private_mode(NamedPrivateMode::Origin.into());
    let top = term.grid().cursor.point.line.0 as usize;
    term.goto(i16::MAX as i32, 0);
    let bottom = term.grid().cursor.point.line.0 as usize;
    if !origin {
        term.unset_private_mode(NamedPrivateMode::Origin.into());
    }
    term.grid_mut().cursor = cursor;
    (top, bottom)
}

fn dump_tabs<T: EventListener>(term: &mut Term<T>, out: &mut String) {
    let cursor = term.grid().cursor.clone();
    let last = term.last_column().0;
    let mut stops = Vec::new();
    term.grid_mut().cursor.point.column = Column(0);
    loop {
        term.move_forward_tabs(1);
        match term.grid().cursor.point.column.0 {
            column if column == last => break,
            column => stops.push(column),
        }
    }
    term.grid_mut().cursor = cursor;
    if !stops.iter().copied().eq((8..last).step_by(8)) {
        out.push_str("\x1b[3g");
        for column in stops {
            let _ = write!(out, "\x1b[1;{}H\x1bH", column + 1);
        }
    }
}

fn dump_colors<T>(term: &Term<T>, out: &mut String) {
    for index in 0..=NamedColor::Cursor as usize {
        let Some(c) = term.colors()[index] else { continue };
        let code = match index {
            0..=255 => format!("4;{index}"),
            _ => (index - 256 + 10).to_string(),
        };
        let _ = write!(out, "\x1b]{code};rgb:{:02x}/{:02x}/{:02x}\x1b\\", c.r, c.g, c.b);
    }
}

/// The attributes text is being printed with.
struct Pen {
    fg: Color,
    bg: Color,
    flags: Flags,
    underline: Option<Color>,
    link: Option<Hyperlink>,
}

impl Default for Pen {
    fn default() -> Self {
        Self {
            fg: Color::Named(NamedColor::Foreground),
            bg: Color::Named(NamedColor::Background),
            flags: Flags::empty(),
            underline: None,
            link: None,
        }
    }
}

impl Pen {
    fn print(&mut self, cell: &Cell, out: &mut String) {
        self.apply(cell, out);
        out.push(if cell.c.is_control() { ' ' } else { cell.c });
        out.extend(cell.zerowidth().unwrap_or_default());
    }

    fn reset(&mut self, out: &mut String) {
        if self.link.is_some() {
            out.push_str("\x1b]8;;\x1b\\");
        }
        out.push_str("\x1b[0m");
        *self = Self::default();
    }

    fn apply(&mut self, cell: &Cell, out: &mut String) {
        const DRAWN: Flags = Flags::INVERSE
            .union(Flags::BOLD_ITALIC)
            .union(Flags::DIM)
            .union(Flags::HIDDEN)
            .union(Flags::STRIKEOUT)
            .union(Flags::ALL_UNDERLINES);
        let link = cell.hyperlink();
        if self.link != link {
            match &link {
                Some(link) => {
                    let _ = write!(out, "\x1b]8;id={};{}\x1b\\", link.id(), link.uri());
                }
                None => out.push_str("\x1b]8;;\x1b\\"),
            }
            self.link = link;
        }

        let new = Self {
            fg: cell.fg,
            bg: cell.bg,
            flags: cell.flags & DRAWN,
            underline: cell.underline_color(),
            link: None,
        };
        if (new.fg, new.bg, new.flags, new.underline)
            == (self.fg, self.bg, self.flags, self.underline)
        {
            return;
        }
        out.push_str("\x1b[0");
        for (flag, code) in [
            (Flags::BOLD, "1"),
            (Flags::DIM, "2"),
            (Flags::ITALIC, "3"),
            (Flags::UNDERLINE, "4"),
            (Flags::DOUBLE_UNDERLINE, "4:2"),
            (Flags::UNDERCURL, "4:3"),
            (Flags::DOTTED_UNDERLINE, "4:4"),
            (Flags::DASHED_UNDERLINE, "4:5"),
            (Flags::INVERSE, "7"),
            (Flags::HIDDEN, "8"),
            (Flags::STRIKEOUT, "9"),
        ] {
            if new.flags.contains(flag) {
                let _ = write!(out, ";{code}");
            }
        }
        color(new.fg, 30, out);
        color(new.bg, 40, out);
        if let Some(underline) = new.underline {
            color(underline, 50, out);
        }
        out.push('m');
        *self = Self { link: self.link.take(), ..new };
    }
}

/// `base` is 30 for text, 40 for background, 50 for underline.
fn color(color: Color, base: u8, out: &mut String) {
    let _ = match color {
        Color::Named(name) => match name as usize {
            i @ 0..=7 if base < 50 => write!(out, ";{}", base as usize + i),
            i @ 8..=15 if base < 50 => write!(out, ";{}", base as usize + 60 + i - 8),
            i @ 0..=15 => write!(out, ";{};5;{i}", base + 8),
            _ => Ok(()),
        },
        Color::Indexed(i) => write!(out, ";{};5;{i}", base + 8),
        Color::Spec(c) => write!(out, ";{};2;{};{};{}", base + 8, c.r, c.g, c.b),
    };
}

pub const BELL: &[u8] = b"\x07";
pub const RESET: &[u8] = b"\x1bc";

/// Follows a stream of output to know which bytes at its end are an unfinished
/// escape code or character: whoever joins now needs them too.
#[derive(Default)]
pub struct Unfinished {
    state: Scan,
    bytes: Vec<u8>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Scan {
    #[default]
    Text,
    /// Rest of a UTF-8 character.
    Character(u8),
    Escape,
    Control,
    /// OSC, DCS and similar, up to their terminator.
    String,
    StringEscape,
}

impl Unfinished {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn feed(&mut self, input: &[u8]) {
        self.feed_with(input, |_, _| ());
    }

    /// Also hand over each OSC or similar code as it ends, without its last byte, and how
    /// much of the input was read by then. Bells and full resets are handed over as they are.
    pub fn feed_with(&mut self, input: &[u8], mut found: impl FnMut(&[u8], usize)) {
        for (at, &byte) in input.iter().enumerate() {
            let before = self.state;
            self.state = Self::next(before, byte);
            if self.state == Scan::Text {
                if matches!((before, byte), (Scan::String, 0x07) | (Scan::StringEscape, b'\\')) {
                    found(&self.bytes, at + 1);
                } else if byte == 0x07 && before != Scan::String {
                    found(BELL, at + 1);
                } else if (before, byte) == (Scan::Escape, b'c') {
                    found(RESET, at + 1);
                }
                self.bytes.clear();
            } else {
                let restarts = byte == 0x1b && !matches!(before, Scan::String)
                    || before == Scan::StringEscape && byte != b'\\'
                    || matches!(before, Scan::Text | Scan::Character(_))
                        && matches!(self.state, Scan::Character(_))
                        && byte >= 0xc0;
                if restarts && before != Scan::StringEscape {
                    self.bytes.clear();
                } else if before == Scan::StringEscape {
                    // The escape ended the string and began something else.
                    self.bytes.clear();
                    self.bytes.push(0x1b);
                }
                self.bytes.push(byte);
            }
        }
    }

    fn next(state: Scan, byte: u8) -> Scan {
        let text = |byte: u8| match byte {
            0x1b => Scan::Escape,
            0xc2..=0xdf => Scan::Character(1),
            0xe0..=0xef => Scan::Character(2),
            0xf0..=0xf4 => Scan::Character(3),
            _ => Scan::Text,
        };
        let escape = |byte: u8| match byte {
            b'[' => Scan::Control,
            b']' | b'P' | b'X' | b'^' | b'_' => Scan::String,
            0x1b | 0x00..=0x17 | 0x19 | 0x1c..=0x2f | 0x7f => Scan::Escape,
            _ => Scan::Text,
        };
        match (state, byte) {
            // Cancel.
            (Scan::Escape | Scan::Control | Scan::String | Scan::StringEscape, 0x18 | 0x1a) => {
                Scan::Text
            }
            (Scan::Text, _) => text(byte),
            (Scan::Character(1), 0x80..=0xbf) => Scan::Text,
            (Scan::Character(n), 0x80..=0xbf) => Scan::Character(n - 1),
            (Scan::Character(_), _) => text(byte),
            (Scan::Escape | Scan::StringEscape, _) => escape(byte),
            (Scan::Control, 0x1b) => Scan::Escape,
            (Scan::Control, 0x40..=0x7e) => Scan::Text,
            (Scan::Control, _) => Scan::Control,
            (Scan::String, 0x07) => Scan::Text,
            (Scan::String, 0x1b) => Scan::StringEscape,
            (Scan::String, _) => Scan::String,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Size;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::vte::ansi::Processor;

    struct Screen {
        term: Term<VoidListener>,
        parser: Processor,
        unfinished: Unfinished,
    }

    impl Screen {
        fn new(size: Size) -> Self {
            let config = Config { scrolling_history: 60, ..Default::default() };
            let term = Term::new(config, &size, VoidListener);
            Self { term, parser: Processor::new(), unfinished: Unfinished::default() }
        }

        fn feed(&mut self, bytes: &[u8]) {
            self.parser.advance(&mut self.term, bytes);
            self.unfinished.feed(bytes);
        }

        fn copy(&mut self) -> Self {
            self.parser.stop_sync(&mut self.term);
            let size = Size { cols: self.term.columns(), lines: self.term.screen_lines() };
            let mut other = Self::new(size);
            let before = describe(&self.term);
            let bytes = dump(&mut self.term);
            assert_eq!(before, describe(&self.term), "dumping must not change the terminal");
            other.feed(&bytes);
            other.feed(self.unfinished.bytes());
            other
        }
    }

    /// All that can be seen or that affects later output, one item per line.
    fn describe(term: &Term<VoidListener>) -> Vec<String> {
        let grid = term.grid();
        let cell = |c: &Cell| {
            let flags = c.flags - Flags::WRAPLINE;
            let c_ = if c.c == '\t' { ' ' } else { c.c };
            // The text colour of a space cannot be seen.
            let plain = is_blank(c);
            format!(
                "{c_:?}{:?}{:?}{:?}{:?}{:?}{:?}",
                if plain { None } else { Some(c.fg) },
                c.bg,
                if plain { Flags::empty() } else { flags },
                c.zerowidth().unwrap_or_default(),
                c.underline_color().filter(|_| !plain),
                // Links without an id get a different one each time.
                c.hyperlink().map(|l| l.uri().to_owned())
            )
        };
        let cursor = |c: &Cursor<Cell>| {
            format!(
                "{:?} {:?} {:?} {:?} {:?} {}",
                c.point, c.template.fg, c.template.bg, c.template.flags, c.charsets,
                c.input_needs_wrap
            )
        };
        let mut out = vec![
            format!("mode {:?}", term.mode()),
            format!("cursor {}", cursor(&grid.cursor)),
            format!("saved {}", cursor(&grid.saved_cursor)),
            format!("style {:?}", term.cursor_style()),
            format!("history {}", term.history_size()),
        ];
        for line in term.topmost_line().0..=term.bottommost_line().0 {
            let row = &grid[Line(line)];
            let next = (line < term.bottommost_line().0).then(|| &grid[Line(line + 1)][..]);
            let cells: Vec<_> = (0..term.columns())
                .map(|c| printable(&row[..], c, next).map_or("=".into(), |c| cell(&c)))
                .collect();
            // Elsewhere, or with no line after it, the mark means nothing.
            // A cursor past the end of a line is made by printing there, which drops it.
            let printed = [&grid.cursor, &grid.saved_cursor]
                .iter()
                .any(|c| c.input_needs_wrap && c.point.line == line);
            let wraps = next.is_some()
                && !printed
                && row[term.last_column()].flags.contains(Flags::WRAPLINE);
            out.push(format!("{line} {wraps}: {}", cells.join(" ")));
        }
        out
    }

    #[track_caller]
    fn assert_same(a: &Screen, b: &Screen, what: &str) {
        for (a, b) in describe(&a.term).iter().zip(&describe(&b.term)) {
            assert_eq!(a, b, "{what}");
        }
    }

    #[track_caller]
    fn check(input: &str) {
        let mut a = Screen::new(Size { cols: 20, lines: 6 });
        a.feed(input.as_bytes());
        let mut b = a.copy();
        assert_same(&a, &b, "after joining");
        for later in ["x\r\ny", "\x1b[?1049l", "\x1b8z\tz\n\n\n\n\n\n\n\nw"] {
            a.feed(later.as_bytes());
            b.feed(later.as_bytes());
            assert_same(&a, &b, "later on");
        }
    }

    #[test]
    fn everyday_output() {
        check("ciao\r\n\x1b[1;31mrosso\x1b[0m è 你好 e\u{301}\r\n$ ");
        check("riga molto più lunga della larghezza del terminale\r\nfine");
        check(&"riga\r\n".repeat(200));
        check("12345678901234567890");
        check("1234567890123456789你x");
        check("\x1b[44mblu\x1b[K\r\n\x1b[0mx");
        check("\x1b]8;;http://a.b\x1b\\link\x1b]8;;\x1b\\ no");
    }

    #[test]
    fn full_screen_programs() {
        check("prima\r\n\x1b[32m\x1b[?1049h\x1b[2J\x1b[2;5r\x1b[?25l\x1b[?1h\x1b[3;3H\x1b[7mvim\x1b[?2004h");
        check("\x1b[2;4r\x1b[?6h\x1b[2;2Hx");
        check("\x1b[3g\x1b[1;4H\x1bH\x1b[1;11H\x1bH\r\ta\tb");
        check("\x1b(0lqqk\x1b[5 q");
        check("\x1b[2;2H\x1b[35m\x1b7\x1b[H\x1b[0m");
        check("\x1b]4;1;rgb:12/34/56\x07\x1b[31mx");
    }

    /// Joining in the middle of an escape code or character must not break it.
    #[test]
    fn joining_at_any_byte() {
        let text = "a\x1b[1;38;2;1;2;3mb\x1b[0m你é😀\x1b]0;titolo\x07c\x1b]8;;http://x\x1b\\d\x1b]8;;\x1b\\\x1b(0q\x1b(B\x1b[?1049h\x1b[2;3Hz\x1bPq#0\x1b\\w\x1b[?1049l!\x1b]0;x\x1b[31my\x1b[3\x18k";
        let bytes = text.as_bytes();
        let size = Size { cols: 20, lines: 6 };
        let mut whole = Screen::new(size);
        whole.feed(bytes);
        for at in 0..=bytes.len() {
            let mut a = Screen::new(size);
            a.feed(&bytes[..at]);
            let mut b = a.copy();
            b.feed(&bytes[at..]);
            assert_same(&whole, &b, &format!("joined at {at}"));
        }
    }

    /// Random mixes of what programs send.
    #[test]
    fn random_output() {
        let pieces = [
            "a", "parola ", "你", "😀", "e\u{301}", "\r\n", "\n", "\r", "\t", "\x08", "\x1b[K",
            "\x1b[1K", "\x1b[J", "\x1b[2J", "\x1b[H", "\x1b[3;7H", "\x1b[6;20H", "\x1b[A", "\x1b[5C",
            "\x1b[2L", "\x1b[2M", "\x1b[3P", "\x1b[3@", "\x1b[4X", "\x1b[S", "\x1b[T", "\x1bM",
            "\x1b[31m", "\x1b[1m", "\x1b[42m", "\x1b[0m", "\x1b[7m", "\x1b[4:3m", "\x1b[58;5;9m",
            "\x1b[38;5;200m", "\x1b[48;2;9;8;7m", "\x1b[95m", "\x1b[2;5r", "\x1b[r", "\x1b7", "\x1b8",
            "\x1b[?1049h", "\x1b[?1049l", "\x1b(0", "\x1b(B", "\x1b[?7l", "\x1b[?7h", "\x1b[4h",
            "\x1b[4l", "\x1b[?6h", "\x1b[?6l", "\x1bH", "\x1b[3g", "\x1b[?25l", "\x1b[?2004h",
            "\x1b[?1002h", "\x1b[2 q", "\x1b[?2026h", "\x1b[?2026l", "12345678901234567890",
        ];
        let mut seed = 1u64;
        let mut random = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for round in 0..4000 {
            let size = Size { cols: 5 + random(20), lines: 2 + random(6) };
            let mut a = Screen::new(size);
            let mut log = String::new();
            for _ in 0..random(80) {
                log.push_str(pieces[random(pieces.len())]);
            }
            a.feed(log.as_bytes());
            a.parser.stop_sync(&mut a.term);
            let (top, bottom) = scroll_region(&mut a.term);
            let line = a.term.grid().cursor.point.line.0 as usize;
            if a.term.mode().contains(TermMode::ORIGIN) && !(top..=bottom).contains(&line) {
                continue;
            }
            let b = a.copy();
            assert_same(&a, &b, &format!("round {round} {size:?} {log:?}"));
        }
    }
}

//! Translation of key presses to the bytes a terminal program expects.

use alacritty_terminal::term::TermMode;
use gtk::gdk::{Key, ModifierType};

pub fn encode(key: Key, mods: ModifierType, mode: TermMode) -> Option<Vec<u8>> {
    let shift = mods.contains(ModifierType::SHIFT_MASK);
    let alt = mods.contains(ModifierType::ALT_MASK);
    let ctrl = mods.contains(ModifierType::CONTROL_MASK);
    if mods.intersects(ModifierType::SUPER_MASK | ModifierType::META_MASK) {
        return None;
    }
    let modifier = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;

    // Cursor-like keys: ESC [ X, ESC O X in application mode, ESC [ 1 ; m X with modifiers.
    let letter = match key {
        Key::Up | Key::KP_Up => Some('A'),
        Key::Down | Key::KP_Down => Some('B'),
        Key::Right | Key::KP_Right => Some('C'),
        Key::Left | Key::KP_Left => Some('D'),
        Key::Home | Key::KP_Home => Some('H'),
        Key::End | Key::KP_End => Some('F'),
        _ => None,
    };
    if let Some(c) = letter {
        return Some(if modifier > 1 {
            format!("\x1b[1;{modifier}{c}").into_bytes()
        } else if mode.contains(TermMode::APP_CURSOR) {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        });
    }

    let function = match key {
        Key::F1 => Some('P'),
        Key::F2 => Some('Q'),
        Key::F3 => Some('R'),
        Key::F4 => Some('S'),
        _ => None,
    };
    if let Some(c) = function {
        return Some(if modifier > 1 {
            format!("\x1b[1;{modifier}{c}").into_bytes()
        } else {
            format!("\x1bO{c}").into_bytes()
        });
    }

    let number = match key {
        Key::Insert | Key::KP_Insert => Some(2),
        Key::Delete | Key::KP_Delete => Some(3),
        Key::Page_Up | Key::KP_Page_Up => Some(5),
        Key::Page_Down | Key::KP_Page_Down => Some(6),
        Key::F5 => Some(15),
        Key::F6 => Some(17),
        Key::F7 => Some(18),
        Key::F8 => Some(19),
        Key::F9 => Some(20),
        Key::F10 => Some(21),
        Key::F11 => Some(23),
        Key::F12 => Some(24),
        _ => None,
    };
    if let Some(n) = number {
        return Some(if modifier > 1 {
            format!("\x1b[{n};{modifier}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        });
    }

    let mut bytes = match key {
        Key::Return | Key::KP_Enter | Key::ISO_Enter => vec![b'\r'],
        Key::BackSpace => vec![if ctrl { 0x08 } else { 0x7f }],
        Key::ISO_Left_Tab => return Some(b"\x1b[Z".to_vec()),
        Key::Tab if shift => return Some(b"\x1b[Z".to_vec()),
        Key::Tab => vec![b'\t'],
        Key::Escape => vec![0x1b],
        _ => {
            let c = key.to_unicode().filter(|c| !c.is_control())?;
            if ctrl {
                vec![control(c)?]
            } else {
                c.to_string().into_bytes()
            }
        }
    };
    if alt {
        bytes.insert(0, 0x1b);
    }
    Some(bytes)
}

fn control(c: char) -> Option<u8> {
    Some(match c.to_ascii_lowercase() {
        c @ 'a'..='z' => c as u8 & 0x1f,
        ' ' | '@' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '/' | '-' | '7' => 0x1f,
        '8' => 0x7f,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: ModifierType = ModifierType::empty();
    const CTRL: ModifierType = ModifierType::CONTROL_MASK;

    #[test]
    fn keys() {
        let plain = TermMode::NONE;
        assert_eq!(encode(Key::Up, NONE, plain).unwrap(), b"\x1b[A");
        assert_eq!(encode(Key::Up, NONE, TermMode::APP_CURSOR).unwrap(), b"\x1bOA");
        assert_eq!(encode(Key::Right, CTRL, plain).unwrap(), b"\x1b[1;5C");
        assert_eq!(encode(Key::c, CTRL, plain).unwrap(), b"\x03");
        assert_eq!(encode(Key::b, ModifierType::ALT_MASK, plain).unwrap(), b"\x1bb");
        assert_eq!(encode(Key::egrave, NONE, plain).unwrap(), "è".as_bytes());
        assert_eq!(encode(Key::Control_L, NONE, plain), None);
    }
}

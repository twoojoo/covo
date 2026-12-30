//! Light and dark palettes matching the GNOME look.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

const DARK: [u32; 16] = [
    0x241f31, 0xed5353, 0x57e389, 0xf5c211, 0x62a0ea, 0xc678dd, 0x33c7de, 0xc0bfbc, //
    0x77767b, 0xff7b72, 0x8ff0a4, 0xf9f06b, 0x99c1f1, 0xdc8add, 0x76e2ee, 0xffffff,
];
const LIGHT: [u32; 16] = [
    0x241f31, 0xc01c28, 0x1a7f45, 0x9c6e03, 0x1a5fb4, 0x813d9c, 0x0b7285, 0x77767b, //
    0x5e5c64, 0xe01b24, 0x26a269, 0xb5835a, 0x3584e4, 0x9141ac, 0x2190a4, 0x9a9996,
];

#[derive(Clone, Copy)]
pub struct Palette {
    ansi: &'static [u32; 16],
    pub fg: Rgb,
    pub bg: Rgb,
    /// Red, green, blue, opacity.
    pub selection: [f32; 4],
}

impl Palette {
    pub fn new(dark: bool) -> Self {
        if dark {
            Self {
                ansi: &DARK,
                fg: rgb(0xf0f0f0),
                bg: rgb(0x1d1d20),
                selection: [0.38, 0.63, 0.92, 0.38],
            }
        } else {
            Self {
                ansi: &LIGHT,
                fg: rgb(0x222226),
                bg: rgb(0xffffff),
                selection: [0.21, 0.52, 0.89, 0.28],
            }
        }
    }

    pub fn resolve(&self, color: Color, custom: &Colors) -> Rgb {
        match color {
            Color::Spec(rgb) => rgb,
            Color::Indexed(i) => self.index(i as usize, custom),
            Color::Named(name) => self.index(name as usize, custom),
        }
    }

    pub fn index(&self, i: usize, custom: &Colors) -> Rgb {
        if let Some(rgb) = custom[i] {
            return rgb;
        }
        const DIM_FIRST: usize = NamedColor::DimBlack as usize;
        const DIM_LAST: usize = NamedColor::DimWhite as usize;
        match i {
            0..=15 => rgb(self.ansi[i]),
            16..=231 => {
                let i = i - 16;
                let level = |v: usize| if v == 0 { 0 } else { (55 + v * 40) as u8 };
                Rgb { r: level(i / 36), g: level(i / 6 % 6), b: level(i % 6) }
            }
            232..=255 => {
                let v = (8 + (i - 232) * 10) as u8;
                Rgb { r: v, g: v, b: v }
            }
            DIM_FIRST..=DIM_LAST => self.dim(rgb(self.ansi[i - DIM_FIRST])),
            _ if i == NamedColor::Background as usize => self.bg,
            _ if i == NamedColor::DimForeground as usize => self.dim(self.fg),
            _ => self.fg,
        }
    }

    /// Blend towards the background, so it works on light and dark.
    pub fn dim(&self, c: Rgb) -> Rgb {
        let mix = |a: u8, b: u8| ((a as u16 * 2 + b as u16) / 3) as u8;
        Rgb { r: mix(c.r, self.bg.r), g: mix(c.g, self.bg.g), b: mix(c.b, self.bg.b) }
    }
}

fn rgb(v: u32) -> Rgb {
    Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
}

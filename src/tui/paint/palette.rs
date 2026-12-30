//! The painters write the dark palette. For a light background, or for no
//! colour at all, the finished output is rewritten on its way to the terminal.

use super::super::{
    ACCENT, BG_BAR, BG_BOX, BG_DIM, BG_TOAST, BLUE, FAINT, FG, GREEN, MUTED, RED, SEL_BG, YELLOW,
};
use crate::config::Theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Palette {
    Dark,
    Light,
    /// `NO_COLOR`.
    Plain,
}

/// Each dark colour and its light counterpart: dark text on light grounds.
/// The tests compute the contrast of every pair.
pub(in crate::tui) const LIGHT: [(&str, &str); 13] = [
    (FG, "\x1b[38;5;236m"),
    (MUTED, "\x1b[38;5;240m"),
    (FAINT, "\x1b[38;5;243m"),
    (ACCENT, "\x1b[38;5;24m"),
    (GREEN, "\x1b[38;5;22m"),
    (YELLOW, "\x1b[38;5;94m"),
    (RED, "\x1b[38;5;124m"),
    (BLUE, "\x1b[38;5;26m"),
    (SEL_BG, "\x1b[48;5;254m"),
    (BG_BAR, "\x1b[48;5;255m"),
    (BG_BOX, "\x1b[48;5;231m"),
    (BG_TOAST, "\x1b[48;5;252m"),
    (BG_DIM, "\x1b[48;5;255m"),
];

impl Palette {
    pub(crate) fn from_env(theme: Theme) -> Palette {
        Self::choose(
            theme,
            std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()),
            std::env::var("COLORFGBG").ok().as_deref(),
        )
    }

    /// `COLORFGBG` is `fg;bg`, or `fg;default;bg`, in the 16 ANSI colours: 7
    /// and 15 are the two whites.
    pub(in crate::tui) fn choose(theme: Theme, no_color: bool, colorfgbg: Option<&str>) -> Palette {
        let background = colorfgbg.and_then(|value| value.rsplit(';').next());
        match theme {
            _ if no_color => Palette::Plain,
            Theme::Light => Palette::Light,
            Theme::Auto if matches!(background, Some("7" | "15")) => Palette::Light,
            Theme::Auto | Theme::Dark => Palette::Dark,
        }
    }

    /// Rewrite painted output for this palette. Every colour is a `38;5` or
    /// `48;5` sequence of its own; bold, reverse video and the cursor moves
    /// stay, so the selection and the text cursor show without colours too.
    pub(crate) fn apply(self, out: &mut String) {
        if self == Palette::Dark {
            return;
        }
        let mut done = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(at) = rest.find("\x1b[") {
            let (text, sequence) = rest.split_at(at);
            done.push_str(text);
            let coloured = sequence.starts_with("\x1b[38;5;") || sequence.starts_with("\x1b[48;5;");
            let end = if coloured { sequence.find('m') } else { None };
            let (colour, after) = sequence.split_at(end.map_or(2, |end| end + 1));
            if end.is_none() {
                done.push_str(colour);
            } else if self == Palette::Light {
                let light = LIGHT.iter().find(|(dark, _)| *dark == colour);
                done.push_str(light.map_or(colour, |(_, light)| light));
            }
            rest = after;
        }
        done.push_str(rest);
        *out = done;
    }
}

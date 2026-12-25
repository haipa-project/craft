use ratatui::style::{Color, Modifier, Style};

use crate::rules::{Cell, CELL_EMPTY, CELL_GARBAGE};

pub const BACKGROUND: Color = Color::Rgb(11, 13, 19);
pub const PANEL: Color = Color::Rgb(20, 24, 35);
pub const BORDER: Color = Color::Rgb(61, 72, 96);
pub const MUTED: Color = Color::Rgb(142, 152, 174);
pub const TEXT: Color = Color::Rgb(226, 232, 240);
pub const ACCENT: Color = Color::Rgb(167, 139, 250);
pub const SUCCESS: Color = Color::Rgb(52, 211, 153);
pub const WARNING: Color = Color::Rgb(251, 191, 36);
pub const ERROR: Color = Color::Rgb(248, 113, 113);
pub const CELL_EMPTY_BG: Color = Color::Rgb(23, 29, 44);
pub const GARBAGE_ACTIVE: Color = Color::Rgb(239, 68, 68);
pub const GARBAGE_PENDING: Color = Color::Rgb(127, 29, 29);

const PIECE_T: Color = Color::Rgb(167, 139, 250);
const PIECE_Z: Color = Color::Rgb(248, 113, 113);
const PIECE_S: Color = Color::Rgb(52, 211, 153);
const PIECE_J: Color = Color::Rgb(96, 165, 250);
const PIECE_L: Color = Color::Rgb(251, 146, 60);
const PIECE_O: Color = Color::Rgb(250, 204, 21);
const PIECE_I: Color = Color::Rgb(34, 211, 238);
const PIECE_GARBAGE: Color = Color::Rgb(148, 163, 184);

pub const fn piece_color(code: Cell) -> Color {
    match code {
        1 => PIECE_T,
        2 => PIECE_Z,
        3 => PIECE_S,
        4 => PIECE_J,
        5 => PIECE_L,
        6 => PIECE_O,
        7 => PIECE_I,
        8 => PIECE_GARBAGE,
        _ => MUTED,
    }
}

pub const fn cell_symbol(code: Cell) -> &'static str {
    if code == CELL_EMPTY {
        " "
    } else if code == CELL_GARBAGE {
        "▒"
    } else {
        "█"
    }
}

pub fn garbage_style(active: bool) -> Style {
    Style::new()
        .fg(if active {
            GARBAGE_ACTIVE
        } else {
            GARBAGE_PENDING
        })
        .bg(CELL_EMPTY_BG)
}

pub fn cell_style(code: Cell) -> Style {
    if code == CELL_EMPTY {
        Style::new().bg(CELL_EMPTY_BG)
    } else {
        Style::new()
            .fg(piece_color(code))
            .bg(CELL_EMPTY_BG)
            .add_modifier(Modifier::BOLD)
    }
}

pub fn piece_text_style(code: Cell) -> Style {
    Style::new()
        .fg(piece_color(code))
        .add_modifier(Modifier::BOLD)
}

pub fn title_style() -> Style {
    Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
}

pub fn border_style() -> Style {
    Style::new().fg(BORDER)
}

pub fn muted_style() -> Style {
    Style::new().fg(MUTED)
}

pub fn text_style() -> Style {
    Style::new().fg(TEXT)
}

pub fn accent_style() -> Style {
    title_style()
}

pub fn success_style() -> Style {
    Style::new().fg(SUCCESS).add_modifier(Modifier::BOLD)
}

pub fn warning_style() -> Style {
    Style::new().fg(WARNING).add_modifier(Modifier::BOLD)
}

pub fn error_style() -> Style {
    Style::new().fg(ERROR).add_modifier(Modifier::BOLD)
}

pub fn state_style(state: &str) -> Style {
    match state {
        "done" | "connected" => success_style(),
        "error" | "disconnected" => error_style(),
        "waiting" | "retrying" | "connecting" | "stopping" => warning_style(),
        _ => accent_style(),
    }
}

pub fn state_label(state: &str) -> &str {
    if state.is_empty() {
        "running"
    } else {
        state
    }
}

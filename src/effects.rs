//! Colors and messages that reward correct answers.

use std::time::Duration;

use ratatui::style::Color;

/// How long the background of the subject flashes.
pub const FLASH: Duration = Duration::from_millis(250);

pub const FLASH_COLOR: Color = Color::Indexed(34); // #00af00

/// Praise for the latest of `streak` correct answers in a row.
pub fn praise(streak: usize) -> &'static str {
    match streak {
        0 | 1 => "正解！",
        2 => "いいね！",
        3 | 4 => "すごい！",
        5..=9 => "絶好調！",
        10..=19 => "最強！",
        _ => "神！",
    }
}

pub fn streak_color(streak: usize) -> Color {
    match streak {
        0..=2 => Color::Green,
        3 | 4 => Color::Cyan,
        5..=9 => Color::Yellow,
        _ => Color::Magenta,
    }
}

//! Key presses, as read from ncurses.

use std::ops::BitOr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Esc,
    Backspace,
    Delete,
    Tab,
    Left,
    Right,
    Up,
    Down,
    F(u8),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyModifiers(u8);

impl KeyModifiers {
    pub const NONE: KeyModifiers = KeyModifiers(0);
    pub const CONTROL: KeyModifiers = KeyModifiers(1);
    pub const ALT: KeyModifiers = KeyModifiers(2);

    pub fn contains(self, other: KeyModifiers) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn intersects(self, other: KeyModifiers) -> bool {
        self.0 & other.0 != 0
    }
}

impl BitOr for KeyModifiers {
    type Output = KeyModifiers;

    fn bitor(self, other: KeyModifiers) -> KeyModifiers {
        KeyModifiers(self.0 | other.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyEvent {
    pub fn new(code: KeyCode, modifiers: KeyModifiers) -> Self {
        Self { code, modifiers }
    }
}

/// The key for a character that ncurses reads, as control characters stand for Ctrl+letter.
pub fn from_character(character: char) -> KeyEvent {
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    match character {
        '\n' | '\r' => key(KeyCode::Enter),
        '\t' => key(KeyCode::Tab),
        '\x08' | '\x7f' => key(KeyCode::Backspace),
        '\x1b' => key(KeyCode::Esc),
        '\x01'..='\x1a' => {
            let letter = (b'a' + character as u8 - 1) as char;
            KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL)
        }
        character => key(KeyCode::Char(character)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_are_ctrl_and_a_letter() {
        let ctrl = |letter| KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL);
        assert_eq!(from_character('\x03'), ctrl('c'));
        assert_eq!(from_character('\x15'), ctrl('u'));
        assert_eq!(from_character('\n').code, KeyCode::Enter);
        assert_eq!(from_character('\x7f').code, KeyCode::Backspace);
        assert_eq!(from_character('足').code, KeyCode::Char('足'));
    }
}

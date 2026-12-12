//! The terminal, through ncurses. It runs tui_ir's instructions and reads keys.
//!
//! ncurses learns what the terminal can do from terminfo, such as fbterm's own color codes.
//! Colors are given as the 256-color palette and reduced on terminals with fewer. Pictures are
//! drawn as sixel images, after ncurses has drawn the rest.

use std::collections::HashMap;
use std::time::Duration;

use pancurses::{Input, Window};

use crate::keys::{self, KeyCode, KeyEvent, KeyModifiers};
use crate::sixel::Graphics;
use crate::tui_ir::{ColorIntegerSize, Execute};
use crate::ui::{Frame, Rect, Style};

/// ncurses keeps color pairs in attributes, which have room for 256 of them.
const MAX_PAIRS: i16 = 255;

/// How long to wait after Esc for the key that it may be Alt with.
const ESCAPE_DELAY: &str = "25";

/// How long to wait, in milliseconds, for the next character of an escape sequence that has begun.
const SEQUENCE_WAIT: i32 = 25;

/// The most characters read of an escape sequence that ncurses does not know.
const MAX_SEQUENCE: usize = 256;

pub struct Terminal {
    window: Window,
    /// The number of colors, or 0 without colors.
    colors: i32,
    max_pairs: i16,
    /// Color pairs by foreground and background, with -1 for the terminal's own color.
    pairs: HashMap<(i16, i16), i16>,
    /// Draws pictures, on terminals that can show them.
    pub graphics: Option<Graphics>,
}

impl Terminal {
    pub fn start() -> Self {
        if std::env::var_os("ESCDELAY").is_none() {
            // SAFETY: nothing else runs yet that could read the environment at the same time.
            unsafe { std::env::set_var("ESCDELAY", ESCAPE_DELAY) };
        }
        let window = pancurses::initscr();
        pancurses::raw();
        pancurses::noecho();
        pancurses::curs_set(0);
        window.keypad(true);
        let mut colors = 0;
        if pancurses::has_colors() {
            pancurses::start_color();
            pancurses::use_default_colors();
            colors = pancurses::COLORS();
        }
        let max_pairs = (pancurses::COLOR_PAIRS() - 1).clamp(0, MAX_PAIRS.into()) as i16;
        Self {
            window,
            colors,
            max_pairs,
            pairs: HashMap::new(),
            graphics: None,
        }
    }

    /// What ncurses knows about the terminal, for a debug report.
    pub fn report(&self) -> String {
        let (width, height) = self.size();
        let mut out = format!(
            "ncurses: {width} cols x {height} rows, {} colors, {} color pairs",
            self.colors, self.max_pairs
        );
        #[cfg(unix)]
        out.push_str(&format!(
            ", terminfo {:?} ({})",
            ncurses::termname(),
            ncurses::longname()
        ));
        out
    }

    pub fn size(&self) -> (u16, u16) {
        let (height, width) = self.window.get_max_yx();
        (width.max(0) as u16, height.max(0) as u16)
    }

    /// Replaces what is shown with `frame`. ncurses sends only what changed.
    pub fn draw(&mut self, mut frame: Frame) {
        let picture = frame.take_pictures().into_iter().next();
        let size = self.size();
        self.window.erase();
        if let Some(rows) = self
            .graphics
            .as_mut()
            .and_then(|graphics| graphics.update(picture, size))
        {
            let rows = Rect {
                height: rows.height.min(size.1.saturating_sub(rows.y)),
                width: rows.width.min(size.0.saturating_sub(rows.x)),
                ..rows
            };
            Graphics::erase(rows, &mut std::io::stdout().lock());
            repaint(rows.y, rows.height);
        }
        frame.draw::<Terminal, Terminal>(self);
        if let Some(graphics) = self.graphics.as_mut() {
            graphics.show(&mut std::io::stdout().lock());
        }
    }

    /// Throws away keys that came before they were asked for, such as the terminal's replies
    /// to questions or what was typed while the program started.
    pub fn discard_input(&mut self) {
        pancurses::flushinp();
    }

    /// Waits up to `timeout` for a key.
    pub fn read_key(&mut self, timeout: Duration) -> Option<KeyEvent> {
        self.window
            .timeout(timeout.as_millis().min(i32::MAX as u128) as i32);
        let key = |code| Some(KeyEvent::new(code, KeyModifiers::NONE));
        match self.window.getch()? {
            // Alt sends Esc before the key.
            Input::Character('\x1b') => {
                self.window.timeout(0);
                match self.window.getch() {
                    // A sequence that ncurses does not know, such as a terminal's reply that came
                    // late or the marks around pasted text. Its characters are not keys.
                    Some(Input::Character(introducer @ ('[' | 'O' | 'P' | ']' | '_')))
                        if self.skip_sequence(introducer) =>
                    {
                        None
                    }
                    Some(Input::Character(character)) if character != '\x1b' => {
                        let mut event = keys::from_character(character);
                        event.modifiers = event.modifiers | KeyModifiers::ALT;
                        Some(event)
                    }
                    _ => key(KeyCode::Esc),
                }
            }
            Input::Character(character) => Some(keys::from_character(character)),
            Input::KeyEnter => key(KeyCode::Enter),
            Input::KeyBackspace => key(KeyCode::Backspace),
            Input::KeyDC => key(KeyCode::Delete),
            Input::KeyLeft => key(KeyCode::Left),
            Input::KeyRight => key(KeyCode::Right),
            Input::KeyUp => key(KeyCode::Up),
            Input::KeyDown => key(KeyCode::Down),
            input => function_key(input).and_then(|number| key(KeyCode::F(number))),
        }
    }

    /// Reads the rest of an escape sequence that begins with Esc and `introducer`. Returns false
    /// if nothing follows at once, which makes it Alt and the introducer, as a person types it.
    fn skip_sequence(&mut self, introducer: char) -> bool {
        // The timeout is 0, so this is what came with the Esc.
        let Some(mut input) = self.window.getch() else {
            return false;
        };
        self.window.timeout(SEQUENCE_WAIT);
        let mut previous = None;
        for _ in 0..MAX_SEQUENCE {
            let Input::Character(character) = input else {
                break;
            };
            if ends_sequence(introducer, previous, character) {
                break;
            }
            previous = Some(character);
            match self.window.getch() {
                Some(next) => input = next,
                None => break,
            }
        }
        true
    }

    /// The color pair for a style's colors, made when it is first needed.
    fn pair(&mut self, style: Style) -> i16 {
        if self.colors == 0 {
            return 0;
        }
        let color =
            |color: crate::ui::Color| color.index().map_or(-1, |index| reduce(index, self.colors));
        let colors = (color(style.fg), color(style.bg));
        if colors == (-1, -1) {
            return 0;
        }
        if let Some(pair) = self.pairs.get(&colors) {
            return *pair;
        }
        if self.pairs.len() >= self.max_pairs as usize {
            // Pairs are defined again for the next frames.
            self.pairs.clear();
        }
        let pair = self.pairs.len() as i16 + 1;
        pancurses::init_pair(pair, colors.0, colors.1);
        self.pairs.insert(colors, pair);
        pair
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        pancurses::endwin();
    }
}

impl Execute<Terminal> for Terminal {
    fn cursor(x: usize, y: usize, terminal: &mut Terminal) {
        terminal.window.mv(y as i32, x as i32);
    }

    fn blob(ptr: *const u8, len: usize, color: ColorIntegerSize, terminal: &mut Terminal) {
        // SAFETY: tui_ir hands over the bytes of a string it was given.
        let text = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) };
        let style = Style::decode(color);
        let mut attributes = pancurses::COLOR_PAIR(terminal.pair(style) as _);
        if style.bold {
            attributes |= pancurses::A_BOLD;
        }
        if style.reversed {
            attributes |= pancurses::A_REVERSE;
        }
        terminal.window.attrset(attributes);
        terminal.window.addstr(text);
        terminal.window.attrset(pancurses::A_NORMAL);
    }

    fn flush(terminal: &mut Terminal) {
        terminal.window.refresh();
    }
}

/// Makes ncurses paint rows again at the next refresh, even where nothing changed, to remove an
/// image from them.
#[cfg(unix)]
fn repaint(y: u16, count: u16) {
    ncurses::wredrawln(ncurses::stdscr(), y.into(), count.into());
}

#[cfg(not(unix))]
fn repaint(_y: u16, _count: u16) {}

/// Whether `character` is the last of an escape sequence that began with Esc and `introducer`,
/// after `previous`.
fn ends_sequence(introducer: char, previous: Option<char>, character: char) -> bool {
    match introducer {
        // CSI: parameters and intermediates, then a final character.
        '[' => ('\x40'..='\x7e').contains(&character),
        // SS3: one character.
        'O' => true,
        // DCS, OSC and APC: a string, then BEL or ST (Esc and a backslash).
        _ => character == '\x07' || (previous == Some('\x1b') && character == '\\'),
    }
}

fn function_key(input: Input) -> Option<u8> {
    Some(match input {
        Input::KeyF1 => 1,
        Input::KeyF2 => 2,
        Input::KeyF3 => 3,
        Input::KeyF4 => 4,
        Input::KeyF5 => 5,
        Input::KeyF6 => 6,
        Input::KeyF7 => 7,
        Input::KeyF8 => 8,
        Input::KeyF9 => 9,
        Input::KeyF10 => 10,
        Input::KeyF11 => 11,
        Input::KeyF12 => 12,
        _ => return None,
    })
}

/// The closest of the terminal's `colors` to a color of the 256-color palette.
fn reduce(index: u8, colors: i32) -> i16 {
    if i32::from(index) < colors {
        return index.into();
    }
    let basic = colors.clamp(8, 16) as usize;
    let (red, green, blue) = rgb(index);
    let distance = |candidate: usize| {
        let (r, g, b) = rgb(candidate as u8);
        let difference = |a: u8, b: u8| (i32::from(a) - i32::from(b)).pow(2);
        difference(red, r) + difference(green, g) + difference(blue, b)
    };
    (0..basic)
        .min_by_key(|candidate| distance(*candidate))
        .unwrap_or(7) as i16
}

/// The usual colors of xterm's palette.
pub fn rgb(index: u8) -> (u8, u8, u8) {
    const BASIC: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (205, 0, 0),
        (0, 205, 0),
        (205, 205, 0),
        (0, 0, 238),
        (205, 0, 205),
        (0, 205, 205),
        (229, 229, 229),
        (127, 127, 127),
        (255, 0, 0),
        (0, 255, 0),
        (255, 255, 0),
        (92, 92, 255),
        (255, 0, 255),
        (0, 255, 255),
        (255, 255, 255),
    ];
    match index {
        0..=15 => BASIC[usize::from(index)],
        16..=231 => {
            let level = |value: u8| if value == 0 { 0 } else { 55 + value * 40 };
            let cube = index - 16;
            (level(cube / 36), level(cube / 6 % 6), level(cube % 6))
        }
        _ => {
            let gray = 8 + (index - 232) * 10;
            (gray, gray, gray)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads `sequence`, which follows Esc and its introducer, and returns how many characters
    /// were read.
    fn read_sequence(introducer: char, sequence: &str) -> usize {
        let mut previous = None;
        for (count, character) in sequence.chars().enumerate() {
            if ends_sequence(introducer, previous, character) {
                return count + 1;
            }
            previous = Some(character);
        }
        sequence.len()
    }

    #[test]
    fn whole_escape_sequences_are_read() {
        // Device attributes and the size of a cell, from a terminal that answered late.
        assert_eq!(read_sequence('[', "?62;4;6;22cabc"), 11);
        assert_eq!(read_sequence('[', "6;20;10tabc"), 8);
        // The marks around pasted text.
        assert_eq!(read_sequence('[', "200~token"), 4);
        assert_eq!(read_sequence('O', "Pabc"), 1);
        assert_eq!(read_sequence(']', "11;rgb:0/0/0\x07abc"), 13);
        assert_eq!(read_sequence('P', "1$r0m\x1b\\abc"), 7);
    }

    #[test]
    fn colors_are_reduced_to_what_the_terminal_has() {
        // The kanji pink, the vocabulary purple and the radical blue on the Linux console.
        assert_eq!(reduce(161, 8), 1);
        assert_eq!(reduce(91, 8), 5);
        assert_eq!(reduce(25, 8), 4);
        assert_eq!(reduce(231, 16), 15);
        assert_eq!(reduce(13, 8), 5);
        assert_eq!(reduce(161, 256), 161);
    }
}

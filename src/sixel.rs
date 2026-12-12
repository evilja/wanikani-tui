//! Sixel images of subjects, on terminals that can show them.
//!
//! ncurses does not know about images, so the area of a picture is drawn as blank cells in its
//! background, and the image is written over them after ncurses has drawn the screen. It is drawn
//! again only when it changes. Writing text to a cell removes the image there, but ncurses may
//! paint blank cells by erasing them, which not every terminal takes to remove images. So the old
//! picture is covered with spaces first, and then ncurses paints its rows again. Images are opaque,
//! so that one drawn over another hides it even where it would be blank.

use std::fmt::Write as _;
use std::io::Write;

use ab_glyph::{Font, FontVec, GlyphId, point};

use crate::config::Sixel;
use crate::fonts;
use crate::pixel::{self, Gray};
use crate::ui::{Picture, Placed, Rect};

/// Shades of the ink, including none.
const LEVELS: usize = 16;

/// Space between lines of text, as a share of their height.
const LINE_GAP: f32 = 0.1;

/// Room at each side of the text, in cells.
const MARGIN: u16 = 1;

/// Draws pictures as sixel images.
pub struct Graphics {
    /// The size of a cell in pixels, as the terminal answered when asked.
    answered_cell: Option<(u16, u16)>,
    /// The font of the `font` setting, or `None` for Kuronuri.
    font: Option<FontVec>,
    /// The picture on the screen, with the size of a cell then.
    shown: Option<(Placed, (u16, u16))>,
    /// A picture to draw once ncurses has drawn the screen.
    pending: Option<(Placed, (u16, u16))>,
    /// The size of the screen in cells. ncurses paints everything again when it changes.
    screen: (u16, u16),
}

impl Graphics {
    /// Starts drawing pictures if the terminal can show sixel images, or the setting says to.
    /// Also returns what went wrong, such as with the font.
    pub fn start(setting: Sixel, font: Option<&str>) -> (Option<Graphics>, Option<String>) {
        if setting == Sixel::Off {
            return (None, None);
        }
        let reply = query::ask();
        let can_show = reply.as_ref().is_some_and(|reply| reply.has_sixel);
        if !can_show && setting == Sixel::Auto {
            return (None, None);
        }
        let answered_cell = reply.and_then(|reply| reply.cell);
        if answered_cell
            .or_else(|| query::cell_from_window(query::WINDOW_TRIES))
            .is_none()
        {
            let problem =
                "sixel images are off, as the terminal does not say how large its cells are";
            return (None, Some(problem.to_string()));
        }
        let (font, problem) = match font {
            Some(name) => match load_font(name) {
                Ok(font) => (Some(font), None),
                Err(problem) => (None, Some(format!("font: {problem}, so it is Kuronuri"))),
            },
            None => (None, None),
        };
        let graphics = Graphics {
            answered_cell,
            font,
            shown: None,
            pending: None,
            screen: (0, 0),
        };
        (Some(graphics), problem)
    }

    /// Decides what to draw once ncurses has drawn the screen. Returns the rows that ncurses must
    /// paint again to remove the picture that was shown.
    pub fn update(&mut self, placed: Option<Placed>, screen: (u16, u16)) -> Option<Rect> {
        // Without an answer to fall back on, a size that is missing for a moment is worth waiting
        // for.
        let tries = if self.answered_cell.is_some() {
            1
        } else {
            query::WINDOW_TRIES
        };
        let cell = query::cell_from_window(tries).or(self.answered_cell)?;
        self.update_with_cell(placed, screen, cell)
    }

    fn update_with_cell(
        &mut self,
        placed: Option<Placed>,
        screen: (u16, u16),
        cell: (u16, u16),
    ) -> Option<Rect> {
        // An image that reaches the last row could make the terminal scroll.
        let wanted = placed
            .filter(|placed| placed.area.bottom() < screen.1)
            .map(|placed| (placed, cell));
        let is_resized = std::mem::replace(&mut self.screen, screen) != screen;
        if wanted == self.shown && !is_resized {
            return None;
        }
        let old = std::mem::replace(&mut self.shown, wanted.clone());
        self.pending = wanted;
        old.map(|(placed, _)| placed.area)
    }

    /// Writes spaces over `area`, to remove an image from it. ncurses does not know, so it must
    /// paint the area again.
    pub fn erase(area: Rect, out: &mut impl Write) {
        let _ = write!(out, "\x1b7\x1b[0m");
        for y in area.y..area.bottom() {
            let spaces = " ".repeat(area.width.into());
            let _ = write!(out, "\x1b[{};{}H{spaces}", y + 1, area.x + 1);
        }
        let _ = write!(out, "\x1b8");
        let _ = out.flush();
    }

    /// Writes the picture that `update` decided on.
    pub fn show(&mut self, out: &mut impl Write) {
        let Some((placed, cell)) = self.pending.take() else {
            return;
        };
        let Some(sixel) = self.draw(&placed, cell) else {
            return;
        };
        // Saved and restored, as ncurses expects the cursor where it left it. The margins are
        // set to the whole screen first: terminals scroll an image that would reach below the
        // bottom margin, and one left from a smaller window, such as 24 rows, moved the picture
        // up and cut off its top in foot. ncurses sets them again when it scrolls.
        let _ = write!(
            out,
            "\x1b7\x1b[r\x1b[{};{}H{sixel}\x1b8",
            placed.area.y + 1,
            placed.area.x + 1
        );
        let _ = out.flush();
    }

    fn draw(&self, placed: &Placed, cell: (u16, u16)) -> Option<String> {
        let drawn = self.render(placed, cell)?;
        Some(encode(&drawn.image, drawn.height, &placed.picture))
    }

    fn render(&self, placed: &Placed, (cell_width, cell_height): (u16, u16)) -> Option<Drawn> {
        let picture = &placed.picture;
        let pixels = |cells: u16, size: u16| usize::from(cells) * usize::from(size);
        let full = (
            pixels(placed.full.width, cell_width),
            pixels(placed.full.height, cell_height),
        );
        let fit = (
            pixels(placed.full.width.saturating_sub(MARGIN * 2), cell_width),
            pixels(picture.rows.min(placed.full.height), cell_height),
        );
        let outlined = self
            .font
            .as_ref()
            .and_then(|font| outline(font, &picture.text, picture.lines, full, fit));
        let is_outline = outlined.is_some();
        let image = outlined.or_else(|| pixel::image(&picture.text, picture.lines, full, fit))?;
        // All of the rows, even if the last band of six pixels is not whole. Rows of the image
        // left out would show the terminal's own background below it. The raster attributes say
        // where the image ends, and the rest of the band is not drawn, so it does not reach the
        // rows below.
        let height = pixels(placed.area.height, cell_height);
        Some(Drawn {
            image,
            height,
            fit,
            is_outline,
        })
    }

    /// What was asked and drawn for the picture on the screen, to find out why it looks wrong.
    pub fn report(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "answered cell (w, h): {:?}", self.answered_cell);
        let _ = writeln!(out, "font loaded: {}", self.font.is_some());
        let _ = writeln!(out, "screen (cols, rows): {:?}", self.screen);
        let Some((placed, cell)) = &self.shown else {
            let _ = writeln!(out, "picture: none on this screen");
            return out;
        };
        let picture = &placed.picture;
        let _ = writeln!(
            out,
            "picture: {:?}, {} line(s), {} row(s) of pixel art",
            picture.text, picture.lines, picture.rows
        );
        let _ = writeln!(out, "  full area (cells): {:?}", placed.full);
        let _ = writeln!(out, "  shown area (cells): {:?}", placed.area);
        let _ = writeln!(out, "  cell used (w, h px): {cell:?}");
        let Some(drawn) = self.render(placed, *cell) else {
            let _ = writeln!(out, "  could not be drawn");
            return out;
        };
        let image = &drawn.image;
        let _ = writeln!(
            out,
            "  drawn with: {}",
            if drawn.is_outline {
                "the font setting"
            } else {
                "Kuronuri"
            }
        );
        let _ = writeln!(
            out,
            "  image (w, h px): ({}, {})",
            image.width, image.height
        );
        let _ = writeln!(out, "  fit (w, h px): {:?}", drawn.fit);
        let _ = writeln!(out, "  sent height (px): {}", drawn.height);
        match ink_bounds(image) {
            Some(((left, top), (right, bottom))) => {
                let _ = writeln!(
                    out,
                    "  ink (px): x {left}..={right}, y {top}..={bottom}; \
                     space left {left}, right {}, above {top}, below in image {}, below in sent \
                     rows {}",
                    image.width - 1 - right,
                    image.height - 1 - bottom,
                    drawn.height.min(image.height) as i64 - 1 - bottom as i64,
                );
            }
            None => {
                let _ = writeln!(out, "  ink: none");
            }
        }
        let sixel = encode(image, drawn.height, picture);
        let header_end = sixel.find('#').unwrap_or(sixel.len());
        let _ = writeln!(out, "  sixel header: {:?}", &sixel[..header_end]);
        let _ = writeln!(out, "  sixel bytes: {}", sixel.len());
        out
    }
}

/// A picture drawn for the screen, before it is encoded.
struct Drawn {
    image: Gray,
    /// How many rows of the image to send.
    height: usize,
    /// The room that the text was fitted in.
    fit: (usize, usize),
    /// Whether it is in the font of the setting, rather than Kuronuri.
    is_outline: bool,
}

/// The first and last columns and rows with ink, as ((left, top), (right, bottom)).
fn ink_bounds(image: &Gray) -> Option<((usize, usize), (usize, usize))> {
    let has_ink = |x: usize, y: usize| image.get(x, y) > 0;
    let rows: Vec<usize> = (0..image.height)
        .filter(|&y| (0..image.width).any(|x| has_ink(x, y)))
        .collect();
    let columns: Vec<usize> = (0..image.width)
        .filter(|&x| (0..image.height).any(|y| has_ink(x, y)))
        .collect();
    Some((
        (*columns.first()?, *rows.first()?),
        (*columns.last()?, *rows.last()?),
    ))
}

/// What the terminal and the system say about the terminal, to find out why pictures look wrong.
/// Asks the terminal again, so it must not be called while ncurses waits for a key.
pub fn terminal_report() -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "startup reply: {:?}",
        query::startup_reply().unwrap_or("(not asked: sixel = off)")
    );
    // The size of the text area in pixels, of a cell, and in cells, the largest sixel image,
    // the color registers, the margins, origin mode, sixel display mode, and the device
    // attributes, which come last.
    let questions =
        "\x1b[14t\x1b[16t\x1b[18t\x1b[?2;1;0S\x1b[?1;1;0S\x1bP$qr\x1b\\\x1b[?6$p\x1b[?80$p\x1b[c";
    let _ = writeln!(out, "asked now: {questions:?}");
    let _ = writeln!(
        out,
        "reply now: {:?}",
        query::ask_raw(questions).unwrap_or_else(|| "(no terminal)".to_string())
    );
    match query::window_size() {
        Some((rows, columns, x_pixels, y_pixels)) => {
            let _ = writeln!(
                out,
                "window size from the system: {columns} cols x {rows} rows, \
                 {x_pixels} x {y_pixels} px"
            );
        }
        None => {
            let _ = writeln!(out, "window size from the system: unknown");
        }
    }
    let _ = writeln!(
        out,
        "cell from the window (w, h px): {:?}",
        query::cell_from_window(1)
    );
    out
}

fn load_font(name: &str) -> Result<FontVec, String> {
    let (path, index) = fonts::find(name)?;
    let data = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let font = FontVec::try_from_vec_and_index(data, index)
        .map_err(|_| format!("{} is not a font that can be read", path.display()))?;
    if font.glyph_id('漢').0 == 0 {
        return Err(format!("{name} has no kanji"));
    }
    Ok(font)
}

/// Draws `text` on `lines` lines in an outline font, as `pixel::image` does. Returns `None` if
/// the font lacks a character, or has its own for a radical without one.
fn outline(
    font: &FontVec,
    text: &str,
    lines: usize,
    (width, height): (usize, usize),
    (fit_width, fit_height): (usize, usize),
) -> Option<Gray> {
    // Radicals without a character are Kuronuri's own drawings, in the private use area.
    let is_drawing = |character: char| ('\u{e000}'..='\u{f8ff}').contains(&character);
    let glyphs: Vec<GlyphId> = text
        .chars()
        .map(|character| {
            let id = font.glyph_id(character);
            (id.0 != 0 && !is_drawing(character)).then_some(id)
        })
        .collect::<Option<_>>()?;
    if glyphs.is_empty() {
        return None;
    }
    let rows: Vec<&[GlyphId]> = glyphs.chunks(glyphs.len().div_ceil(lines.max(1))).collect();
    let advance =
        |row: &[GlyphId]| -> f32 { row.iter().map(|id| font.h_advance_unscaled(*id)).sum() };
    let widest = rows.iter().map(|row| advance(row)).fold(0.0, f32::max);
    let count = rows.len() as f32;
    let unit_height = font.height_unscaled();
    // The height of a line in pixels, which is what ab_glyph scales by.
    let size = (fit_height as f32 / (count + LINE_GAP * (count - 1.0)))
        .min(fit_width as f32 * unit_height / widest.max(1.0));
    if size < 4.0 {
        return None;
    }
    let scale = size / unit_height;
    let mut outlined = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let baseline = index as f32 * size * (1.0 + LINE_GAP) + font.ascent_unscaled() * scale;
        let mut x = (width as f32 - advance(row) * scale) / 2.0;
        for id in *row {
            let glyph = id.with_scale_and_position(size, point(x, baseline));
            outlined.extend(font.outline_glyph(glyph));
            x += font.h_advance_unscaled(*id) * scale;
        }
    }
    // Centered by the ink, as fonts place characters in their lines unevenly, such as Noto's
    // kanji, which sit low.
    let ink_top = outlined
        .iter()
        .map(|glyph| glyph.px_bounds().min.y)
        .fold(f32::MAX, f32::min);
    let ink_bottom = outlined
        .iter()
        .map(|glyph| glyph.px_bounds().max.y)
        .fold(f32::MIN, f32::max);
    if ink_top > ink_bottom {
        return None;
    }
    let shift = ((height as f32 - (ink_bottom - ink_top)) / 2.0 - ink_top).round() as i64;
    let mut image = Gray::new(width, height);
    for glyph in outlined {
        let bounds = glyph.px_bounds();
        glyph.draw(|glyph_x, glyph_y, coverage| {
            let x = bounds.min.x as i64 + i64::from(glyph_x);
            let y = bounds.min.y as i64 + i64::from(glyph_y) + shift;
            image.add(x, y, coverage);
        });
    }
    Some(image)
}

/// Writes the first `height` rows of an image as sixel, in shades from the background to the ink.
fn encode(image: &Gray, height: usize, picture: &Picture) -> String {
    let height = height.min(image.height);
    let width = image.width;
    let rgb = |color: crate::ui::Color| color.index().map_or((0, 0, 0), crate::curses::rgb);
    let (ink, background) = (rgb(picture.ink), rgb(picture.background));
    let level = |pixel: u8| (usize::from(pixel) * (LEVELS - 1) + 127) / 255;

    let mut out = format!("\x1bP0;1;0q\"1;1;{width};{height}");
    for shade in 0..LEVELS {
        let mix = |from: u8, to: u8| {
            let value = f32::from(from)
                + (f32::from(to) - f32::from(from)) * shade as f32 / (LEVELS - 1) as f32;
            (value * 100.0 / 255.0).round() as u8
        };
        out.push_str(&format!(
            "#{shade};2;{};{};{}",
            mix(background.0, ink.0),
            mix(background.1, ink.1),
            mix(background.2, ink.2)
        ));
    }
    let bands = height.div_ceil(6);
    for band in 0..bands {
        let mut is_first = true;
        for shade in 0..LEVELS {
            let sixels: Vec<u8> = (0..width)
                .map(|x| {
                    (0..6)
                        .filter(|row| {
                            let y = band * 6 + row;
                            y < height && level(image.get(x, y)) == shade
                        })
                        .fold(0, |bits, row| bits | 1 << row)
                })
                .collect();
            let Some(end) = sixels.iter().rposition(|bits| *bits != 0) else {
                continue;
            };
            if !is_first {
                // Back to the start of the band, for the next shade.
                out.push('$');
            }
            is_first = false;
            out.push_str(&format!("#{shade}"));
            for run in sixels[..=end].chunk_by(|left, right| left == right) {
                let character = char::from(63 + run[0]);
                if run.len() > 3 {
                    out.push_str(&format!("!{}{character}", run.len()));
                } else {
                    (0..run.len()).for_each(|_| out.push(character));
                }
            }
        }
        if band + 1 < bands {
            out.push('-');
        }
    }
    out.push_str("\x1b\\");
    out
}

/// Asking the terminal what it can do.
mod query {
    /// What the terminal answered.
    #[derive(Debug, Default, PartialEq, Eq)]
    pub struct Reply {
        pub has_sixel: bool,
        /// The width and height of a cell in pixels.
        pub cell: Option<(u16, u16)>,
    }

    /// Reads the reply to the queries for the size of a cell (`CSI 16 t`) and the device
    /// attributes (`CSI c`), whose 4 means sixel.
    pub fn parse(reply: &str) -> Reply {
        let attributes = reply.find("\x1b[?").and_then(|start| {
            let rest = &reply[start + 3..];
            rest.find('c').map(|end| &rest[..end])
        });
        let has_sixel =
            attributes.is_some_and(|attributes| attributes.split(';').any(|value| value == "4"));
        let cell = reply.find("\x1b[6;").and_then(|start| {
            let rest = &reply[start + 4..];
            let (height, rest) = rest.split_once(';')?;
            let (width, _) = rest.split_once('t')?;
            let size = (width.parse().ok()?, height.parse().ok()?);
            (size.0 > 0 && size.1 > 0).then_some(size)
        });
        Reply { has_sixel, cell }
    }

    /// How many times to ask the window for its size in pixels when it does not say.
    pub const WINDOW_TRIES: u32 = 5;

    /// The reply to the questions at the start, as it came, for debugging.
    static STARTUP_REPLY: std::sync::OnceLock<String> = std::sync::OnceLock::new();

    pub fn startup_reply() -> Option<&'static str> {
        STARTUP_REPLY.get().map(String::as_str)
    }

    /// Asks the size of a cell and the device attributes.
    pub fn ask() -> Option<Reply> {
        let reply = ask_raw("\x1b[16t\x1b[c")?;
        let _ = STARTUP_REPLY.set(reply.clone());
        Some(parse(&reply))
    }

    #[cfg(unix)]
    pub use unix::{ask_raw, cell_from_window, window_size};

    #[cfg(not(unix))]
    pub fn ask_raw(_questions: &str) -> Option<String> {
        None
    }

    #[cfg(not(unix))]
    pub fn window_size() -> Option<(u16, u16, u16, u16)> {
        None
    }

    #[cfg(not(unix))]
    pub fn cell_from_window(_tries: u32) -> Option<(u16, u16)> {
        None
    }

    #[cfg(unix)]
    mod unix {
        use std::fs::{File, OpenOptions};
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;
        use std::time::{Duration, Instant};

        /// Terminals answer at once, but over a slow connection it takes longer. An answer that
        /// comes later would be read as keys.
        const TIMEOUT: Duration = Duration::from_secs(1);

        /// Writes `questions`, which must end with the one for the device attributes, and
        /// returns what the terminal answered.
        pub fn ask_raw(questions: &str) -> Option<String> {
            let tty = OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/tty")
                .ok()?;
            let fd = tty.as_raw_fd();
            // SAFETY: termios is plain data that tcgetattr fills in.
            let mut saved: libc::termios = unsafe { std::mem::zeroed() };
            // SAFETY: fd is open for the call, and saved is a termios.
            if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
                return None;
            }
            let mut raw = saved;
            raw.c_lflag &= !(libc::ICANON | libc::ECHO);
            // Reads wait up to a tenth of a second. poll() cannot be used, as it does not work on
            // /dev/tty on macOS.
            raw.c_cc[libc::VMIN] = 0;
            raw.c_cc[libc::VTIME] = 1;
            // SAFETY: as above.
            unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) };
            let reply = exchange(&tty, questions);
            // SAFETY: as above.
            unsafe { libc::tcsetattr(fd, libc::TCSANOW, &saved) };
            reply
        }

        /// Asks, and reads until the device attributes, which every terminal answers last.
        fn exchange(mut tty: &File, questions: &str) -> Option<String> {
            tty.write_all(questions.as_bytes()).ok()?;
            let deadline = Instant::now() + TIMEOUT;
            let mut reply = Vec::new();
            loop {
                let text = String::from_utf8_lossy(&reply);
                if text
                    .find("\x1b[?")
                    .is_some_and(|start| text[start..].contains('c'))
                {
                    break;
                }
                if Instant::now() >= deadline {
                    break;
                }
                let mut buffer = [0; 256];
                match tty.read(&mut buffer) {
                    // Nothing yet.
                    Ok(0) => {}
                    Ok(read) => reply.extend_from_slice(&buffer[..read]),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            Some(String::from_utf8_lossy(&reply).into_owned())
        }

        /// How long to wait before asking the window again.
        const RETRY_WAIT: Duration = Duration::from_millis(20);

        /// The size of a cell from the size of the window in pixels, which follows changes in
        /// the font size. Not every terminal knows it, and one that does can leave it out for a
        /// moment, such as just after the window opens or while it is resized, so this asks up
        /// to `tries` times.
        pub fn cell_from_window(tries: u32) -> Option<(u16, u16)> {
            for attempt in 0..tries {
                if attempt > 0 {
                    std::thread::sleep(RETRY_WAIT);
                }
                if let Some(cell) = window_cell() {
                    return Some(cell);
                }
            }
            None
        }

        fn window_cell() -> Option<(u16, u16)> {
            let (rows, columns, x_pixels, y_pixels) = window_size()?;
            let cell = (x_pixels.checked_div(columns)?, y_pixels.checked_div(rows)?);
            (cell.0 > 0 && cell.1 > 0).then_some(cell)
        }

        /// Rows, columns, and the width and height in pixels, as the system knows the window.
        pub fn window_size() -> Option<(u16, u16, u16, u16)> {
            // SAFETY: winsize is plain data that the ioctl fills in.
            let mut size: libc::winsize = unsafe { std::mem::zeroed() };
            loop {
                // SAFETY: TIOCGWINSZ writes a winsize.
                if unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) } == 0 {
                    break;
                }
                if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    return None;
                }
            }
            Some((size.ws_row, size.ws_col, size.ws_xpixel, size.ws_ypixel))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Color;

    #[test]
    fn replies_are_read() {
        let reply = query::parse("\x1b[6;20;10t\x1b[?62;4;6;22c");
        assert_eq!(
            reply,
            query::Reply {
                has_sixel: true,
                cell: Some((10, 20))
            }
        );
        let reply = query::parse("\x1b[?62;22;42c");
        assert_eq!(reply, query::Reply::default());
        assert!(!query::parse("\x1b[?1;2c").has_sixel);
        assert!(query::parse("\x1b[?4c").has_sixel);
    }

    fn picture() -> Picture {
        Picture {
            text: "輪".to_string(),
            lines: 1,
            rows: 2,
            ink: Color::Indexed(231),
            background: Color::Indexed(161),
        }
    }

    #[test]
    fn images_are_encoded_in_bands_of_shades() {
        let mut image = Gray::new(4, 7);
        image.add(0, 0, 1.0);
        image.add(1, 0, 1.0);
        image.add(2, 0, 1.0);
        image.add(3, 0, 1.0);
        image.add(0, 1, 1.0);
        image.add(1, 6, 0.5);
        let sixel = encode(&image, 7, &picture());
        assert!(sixel.starts_with("\x1bP0;1;0q\"1;1;4;7#0;2;84;0;37#1;2;"));
        // Full ink is white, and half is between it and the background.
        assert!(sixel.contains("#15;2;100;100;100"));
        assert!(sixel.contains("#8;2;93;53;71"));
        // 63 + 1 for the top row, 63 + 3 for the top two.
        // The background is drawn as well.
        assert!(
            sixel.ends_with("#0{}}}$#15B@@@-#0@?@@$#8?@\x1b\\"),
            "{sixel:?}"
        );
        // Rows below `height` are left out.
        assert!(encode(&image, 6, &picture()).ends_with("#15B@@@\x1b\\"));
    }

    /// The rows above and below the ink of an image.
    fn space_above_and_below(image: &Gray) -> (usize, usize) {
        let rows: Vec<usize> = (0..image.height)
            .filter(|y| (0..image.width).any(|x| image.get(x, *y) > 0))
            .collect();
        (rows[0], image.height - 1 - rows[rows.len() - 1])
    }

    #[test]
    fn outline_text_is_centered_by_its_ink() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tools/bake-font/NotoSerifSC-subset.ttf"
        );
        let font = FontVec::try_from_vec(std::fs::read(path).unwrap()).unwrap();
        for (text, lines) in [("业", 1), ("丆业", 1), ("丆业", 2)] {
            let image = outline(&font, text, lines, (400, 300), (380, 200)).unwrap();
            let (above, below) = space_above_and_below(&image);
            assert!(
                above.abs_diff(below) <= 1,
                "{text}: {above} above, {below} below"
            );
        }
    }

    #[test]
    fn images_cover_all_of_their_rows() {
        // 3 rows of 17 pixels are 51, which is not whole bands of six.
        let placed = Placed {
            area: Rect::new(0, 0, 10, 3),
            full: Rect::new(0, 0, 10, 4),
            picture: picture(),
        };
        let graphics = Graphics {
            answered_cell: None,
            font: None,
            shown: None,
            pending: None,
            screen: (0, 0),
        };
        let sixel = graphics.draw(&placed, (8, 17)).unwrap();
        assert!(sixel.starts_with("\x1bP0;1;0q\"1;1;80;51#"), "{sixel:?}");
    }

    #[test]
    fn the_picture_is_described_for_debugging() {
        let mut graphics = Graphics {
            answered_cell: Some((10, 20)),
            font: None,
            shown: None,
            pending: None,
            screen: (80, 24),
        };
        assert!(graphics.report().contains("picture: none"));
        let placed = Placed {
            area: Rect::new(0, 1, 10, 4),
            full: Rect::new(0, 1, 10, 4),
            picture: picture(),
        };
        graphics.update_with_cell(Some(placed), (80, 24), (10, 20));
        let report = graphics.report();
        assert!(report.contains("cell used (w, h px): (10, 20)"), "{report}");
        assert!(report.contains("drawn with: Kuronuri"), "{report}");
        assert!(report.contains("image (w, h px): (100, 80)"), "{report}");
        assert!(report.contains("ink (px): x "), "{report}");
        assert!(
            report.contains("sixel header: \"\\u{1b}P0;1;0q\\\"1;1;100;80\""),
            "{report}"
        );
    }

    #[test]
    fn pictures_are_drawn_again_only_when_they_change() {
        let placed = Placed {
            area: Rect::new(0, 1, 10, 4),
            full: Rect::new(0, 1, 10, 4),
            picture: picture(),
        };
        let mut graphics = Graphics {
            answered_cell: Some((10, 20)),
            font: None,
            shown: None,
            pending: None,
            screen: (0, 0),
        };
        assert_eq!(
            graphics.update_with_cell(Some(placed.clone()), (80, 24), (10, 20)),
            None
        );
        assert!(graphics.pending.is_some());
        let mut out = Vec::new();
        graphics.show(&mut out);
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("\x1b7\x1b[r\x1b[2;1H\x1bP0;1;0q\"1;1;100;80"));
        assert!(out.ends_with("\x1b\\\x1b8"));

        assert_eq!(
            graphics.update_with_cell(Some(placed.clone()), (80, 24), (10, 20)),
            None
        );
        assert!(graphics.pending.is_none());
        // Drawn again after the terminal is resized.
        assert_eq!(
            graphics.update_with_cell(Some(placed.clone()), (81, 24), (10, 20)),
            Some(placed.area)
        );
        assert!(graphics.pending.is_some());
        let moved = Placed {
            area: Rect::new(0, 2, 10, 4),
            ..placed.clone()
        };
        assert_eq!(
            graphics.update_with_cell(Some(moved), (80, 24), (10, 20)),
            Some(placed.area)
        );
        // Not at the bottom of the screen.
        assert_eq!(
            graphics.update_with_cell(Some(placed), (80, 5), (10, 20)),
            Some(Rect::new(0, 2, 10, 4))
        );
        assert!(graphics.pending.is_none());
    }
}

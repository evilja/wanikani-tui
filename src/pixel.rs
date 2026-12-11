//! Draws text as pixel art using the Kuronuri pixel fonts.
//!
//! Terminal cells are about twice as tall as they are wide, so two pixels are stacked in each cell
//! to make them square. Block characters that fill half a cell may be smaller than a row, leaving
//! gaps, and may not match the color of backgrounds in translucent windows. Backgrounds always
//! fill their cell, so in the largest font strokes are snapped to whole cells where possible. Smaller
//! fonts have no room for that, so their pixels are drawn as they are.
//!
//! Terminals that show sixel images get the pixels themselves, scaled to the size of the cells.

use crate::ui::{Color, Line, Modifier, Span, Style};

/// The file format is described in `tools/bake-font`.
static FONT_50: Font = Font(include_bytes!("../assets/kuronuri/kuronuri-20.bin"));
static FONT_28: Font = Font(include_bytes!("../assets/kuronuri/kuronuri-35.bin"));
static FONT_20: Font = Font(include_bytes!("../assets/kuronuri/kuronuri-50.bin"));
static FONT_14: Font = Font(include_bytes!("../assets/kuronuri/kuronuri-70.bin"));

/// From most to least detailed.
static FONTS: [&Font; 4] = [&FONT_50, &FONT_28, &FONT_20, &FONT_14];

/// Ink drawn with block characters. Slightly darker than white, to match how white backgrounds
/// look in a translucent window.
const BLOCK_INK: Color = Color::Indexed(255); // #eeeeee

/// Smaller fonts do not have enough room between strokes to move them.
const MIN_SNAP_HEIGHT: usize = 40;

/// How many changed pixels are as bad as a block character.
const HALF_BADNESS: usize = 2;

const FILE_HEADER: usize = 2;
const GLYPH_HEADER: usize = 5;

/// Blank pixels between lines.
const LINE_GAP: usize = 2;

struct Font(&'static [u8]);

impl Font {
    /// Height of a line of text in pixels.
    fn height(&self) -> usize {
        self.0[0].into()
    }

    /// Blank pixels between characters, so that neighboring strokes do not run together.
    fn spacing(&self) -> usize {
        usize::from(self.0[1]) / 14
    }

    /// Blank pixels kept at each side of a character, about as many as kanji have. Characters with
    /// more, such as narrow kana, are trimmed, so that they are as close together as kanji.
    fn max_bearing(&self) -> usize {
        usize::from(self.0[1]).div_ceil(25)
    }

    fn row_bytes(&self) -> usize {
        usize::from(self.0[1]).div_ceil(8)
    }

    /// Finds a glyph by binary search, as the records are sorted by character.
    fn glyph(&self, character: char) -> Option<Glyph> {
        let record_size = GLYPH_HEADER + self.height() * self.row_bytes();
        let records = &self.0[FILE_HEADER..];
        let count = records.len() / record_size;
        let record = |index: usize| &records[index * record_size..(index + 1) * record_size];

        let (mut low, mut high) = (0, count);
        while low < high {
            let middle = (low + high) / 2;
            let candidate = record(middle);
            let code = u32::from_le_bytes(candidate[..4].try_into().ok()?);
            match code.cmp(&u32::from(character)) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => {
                    let mut glyph = Glyph {
                        left: 0,
                        width: candidate[4].into(),
                        row_bytes: self.row_bytes(),
                        bitmap: &candidate[GLYPH_HEADER..],
                    };
                    glyph.trim(self.height(), self.max_bearing());
                    return Some(glyph);
                }
            }
        }
        None
    }

    fn glyphs(&self, text: &str) -> Option<Vec<Glyph>> {
        text.chars()
            .map(|character| self.glyph(character))
            .collect()
    }
}

#[derive(Clone, Copy)]
struct Glyph {
    /// The first column of the bitmap that is drawn.
    left: usize,
    /// Width in pixels of the columns that are drawn.
    width: usize,
    row_bytes: usize,
    bitmap: &'static [u8],
}

impl Glyph {
    /// Leaves out blank columns at the sides, except for `max_bearing` of them.
    fn trim(&mut self, height: usize, max_bearing: usize) {
        let is_inked = |x: usize| (0..height).any(|y| self.is_set(x, y));
        let Some(first) = (0..self.width).find(|x| is_inked(*x)) else {
            return;
        };
        let last = (0..self.width).rfind(|x| is_inked(*x)).unwrap_or(first);
        let left = first.saturating_sub(max_bearing);
        let right = (last + 1 + max_bearing).min(self.width);
        self.left = left;
        self.width = right - left;
    }

    /// Whether the pixel at `x`, counted from the first column that is drawn, and `y` is set.
    fn is_set(&self, x: usize, y: usize) -> bool {
        let x = self.left + x;
        self.bitmap
            .get(y * self.row_bytes + x / 8)
            .is_some_and(|byte| byte >> (x % 8) & 1 == 1)
    }
}

/// Slugs of radicals that have no character, whose drawings start at `FIRST_RADICAL` in the fonts.
const RADICALS: [&str; 15] = [
    "beggar",
    "cactus",
    "comb",
    "creeper",
    "death-star",
    "elf",
    "explosion",
    "hills",
    "kick",
    "pope",
    "psychopath",
    "rib-cage",
    "satellite",
    "tofu",
    "yurt",
];
const FIRST_RADICAL: u32 = 0xE000;

/// Returns the text to `render` for a radical that has no character.
pub fn radical(slug: &str) -> Option<String> {
    let index = RADICALS.iter().position(|radical| *radical == slug)?;
    char::from_u32(FIRST_RADICAL + index as u32).map(String::from)
}

/// Renders `text` in the most detailed font that fits in `max_width` by `max_height` cells.
/// Wraps it only if the alternative is the least detailed font, or not fitting at all.
///
/// All returned lines have the same width. Returns `None` if the text does not fit at all or
/// contains a character the fonts lack, so the caller can show plain text instead.
#[cfg(test)]
pub fn render(text: &str, max_width: usize, max_height: usize) -> Option<Vec<Line>> {
    render_lines(text, max_width, max_height).map(|(lines, _)| lines)
}

/// Like `render`, but also returns how many lines the text was split into.
pub fn render_lines(text: &str, max_width: usize, max_height: usize) -> Option<(Vec<Line>, usize)> {
    if text.is_empty() {
        return None;
    }

    let draw = |font: &Font, count| {
        let bitmap = draw_text(text, font, count, max_width, max_height)?;
        let cells = if font.height() >= MIN_SNAP_HEIGHT {
            snap_best(&bitmap)
        } else {
            exact(&bitmap)
        };
        Some((cells.iter().map(|row| styled_line(row)).collect(), count))
    };
    FONTS[..FONTS.len() - 1]
        .iter()
        .find_map(|font| draw(font, 1))
        .or_else(|| {
            FONTS
                .iter()
                .find_map(|font| (1..=text.chars().count()).find_map(|count| draw(font, count)))
        })
}

type Bitmap = Vec<Vec<bool>>;

/// How much of each pixel is inked, from 0 to 255.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gray {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl Gray {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width * height],
        }
    }

    pub fn get(&self, x: usize, y: usize) -> u8 {
        self.pixels[y * self.width + x]
    }

    /// Adds `coverage`, from 0 to 1, to a pixel if it is in the image.
    pub fn add(&mut self, x: i64, y: i64, coverage: f32) {
        if (0..self.width as i64).contains(&x) && (0..self.height as i64).contains(&y) {
            let pixel = &mut self.pixels[y as usize * self.width + x as usize];
            *pixel = (f32::from(*pixel) + coverage * 255.0).round().min(255.0) as u8;
        }
    }
}

/// Draws `text` on `lines` lines as an image of `width` by `height` pixels, as large as fits in
/// `fit_width` by `fit_height` of its middle. Picks the most detailed font that needs no shrinking,
/// and scales it by a whole number where that is close, to keep its pixels square and sharp.
pub fn image(
    text: &str,
    lines: usize,
    (width, height): (usize, usize),
    (fit_width, fit_height): (usize, usize),
) -> Option<Gray> {
    let bitmaps: Vec<Bitmap> = FONTS
        .iter()
        .map(|font| draw_text(text, font, lines, usize::MAX, usize::MAX / 2))
        .collect::<Option<_>>()?;
    let scale = |bitmap: &Bitmap| {
        let bitmap_width = bitmap.first().map_or(0, Vec::len).max(1);
        let scale =
            (fit_width as f32 / bitmap_width as f32).min(fit_height as f32 / bitmap.len() as f32);
        if scale >= 1.0 && scale.floor() >= scale * 0.85 {
            scale.floor()
        } else {
            scale
        }
    };
    let bitmap = bitmaps
        .iter()
        .find(|bitmap| scale(bitmap) >= 1.0)
        .unwrap_or(&bitmaps[0]);
    let scale = scale(bitmap);
    if scale.is_nan() || scale <= 0.0 {
        return None;
    }
    Some(resample(bitmap, scale, width, height))
}

/// Scales a bitmap by `scale` into the middle of an image, by how much of each pixel it covers.
fn resample(bitmap: &Bitmap, scale: f32, width: usize, height: usize) -> Gray {
    let source_width = bitmap.first().map_or(0, Vec::len);
    let left = (width as f32 - source_width as f32 * scale) / 2.0;
    let top = (height as f32 - bitmap.len() as f32 * scale) / 2.0;
    // Whole pixels at the edges, so that pixels scaled by a whole number stay sharp.
    let (left, top) = (left.round(), top.round());
    // The parts of the source pixels that an image pixel covers, on one axis.
    let overlaps = |pixel: usize, start: f32, length: usize| {
        let from = (pixel as f32 - start) / scale;
        let to = from + 1.0 / scale;
        let first = from.floor().max(0.0) as usize;
        let last = (to.ceil().max(0.0) as usize).min(length);
        (first..last)
            .map(move |source| {
                let overlap = to.min(source as f32 + 1.0) - from.max(source as f32);
                (source, overlap * scale)
            })
            .filter(|(_, overlap)| *overlap > 0.0)
    };
    let mut image = Gray::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let mut coverage = 0.0;
            for (source_y, weight_y) in overlaps(y, top, bitmap.len()) {
                for (source_x, weight_x) in overlaps(x, left, source_width) {
                    if bitmap[source_y][source_x] {
                        coverage += weight_x * weight_y;
                    }
                }
            }
            image.add(x as i64, y as i64, coverage);
        }
    }
    image
}

/// Draws `text` on `count` lines of about equal length, if it fits.
fn draw_text(
    text: &str,
    font: &Font,
    count: usize,
    max_width: usize,
    max_height: usize,
) -> Option<Bitmap> {
    let glyphs = font.glyphs(text)?;
    let lines: Vec<&[Glyph]> = glyphs.chunks(glyphs.len().div_ceil(count)).collect();
    let width = lines
        .iter()
        .map(|line| line_width(line, font.spacing()))
        .max()?;
    let mut bitmap = Bitmap::new();
    for line in lines {
        if !bitmap.is_empty() {
            bitmap.extend(vec![vec![false; width]; LINE_GAP]);
        }
        bitmap.extend(draw_line(line, font, width));
    }

    let bitmap = crop_rows(bitmap, max_height * 2)?;
    Some(transpose(&crop_rows(transpose(&bitmap), max_width)?))
}

/// Removes blank rows from the top and bottom until there are at most `max`, if possible.
fn crop_rows(mut bitmap: Bitmap, max: usize) -> Option<Bitmap> {
    let is_blank = |row: Option<&Vec<bool>>| row.is_some_and(|row| !row.contains(&true));
    let mut prefers_top = false;
    while bitmap.len() > max {
        let (top, bottom) = (is_blank(bitmap.first()), is_blank(bitmap.last()));
        if top && (prefers_top || !bottom) {
            bitmap.remove(0);
        } else if bottom {
            bitmap.pop();
        } else {
            return None;
        }
        prefers_top = !prefers_top;
    }
    Some(bitmap)
}

fn transpose(bitmap: &Bitmap) -> Bitmap {
    let width = bitmap.first().map_or(0, Vec::len);
    (0..width)
        .map(|x| bitmap.iter().map(|row| row[x]).collect())
        .collect()
}

fn line_width(glyphs: &[Glyph], spacing: usize) -> usize {
    let glyph_widths: usize = glyphs.iter().map(|glyph| glyph.width).sum();
    glyph_widths + spacing * glyphs.len().saturating_sub(1)
}

fn draw_line(glyphs: &[Glyph], font: &Font, width: usize) -> Bitmap {
    let left = (width - line_width(glyphs, font.spacing())) / 2;
    (0..font.height())
        .map(|y| {
            let mut pixels = vec![false; width];
            let mut start = left;
            for glyph in glyphs {
                for x in 0..glyph.width {
                    pixels[start + x] = glyph.is_set(x, y);
                }
                start += glyph.width + font.spacing();
            }
            pixels
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cell {
    Blank,
    Full,
    Upper,
    Lower,
    /// The upper half, reaching all the way to the cell above.
    UpperJoined,
}

impl Cell {
    /// Picks a cell from its two pixels and the ones above and below it.
    ///
    /// `snap_down` says which way to move the edge of a stroke that is in the middle of the cell.
    fn new(
        above: bool,
        upper: bool,
        lower: bool,
        below: bool,
        two_above: bool,
        snap_down: bool,
    ) -> Self {
        match (upper, lower) {
            (true, true) => Cell::Full,
            (false, false) => Cell::Blank,
            // Too thin to snap. These do not touch other ink, so they leave no gaps.
            (true, false) if !above => Cell::Upper,
            (false, true) if !below => Cell::Lower,
            // The end of a stroke. Snapping up shortens it, which must not remove it entirely.
            (true, false) if snap_down && (!below || !two_above) => Cell::Full,
            (true, false) => Cell::Blank,
            // The start of a stroke, kept apart from any stroke above.
            (false, true) if !snap_down && !above => Cell::Full,
            (false, true) if above => Cell::Lower,
            (false, true) => Cell::Blank,
        }
    }

    fn pixels(self) -> (bool, bool) {
        match self {
            Cell::Blank => (false, false),
            Cell::Full => (true, true),
            Cell::Upper | Cell::UpperJoined => (true, false),
            Cell::Lower => (false, true),
        }
    }

    fn symbol(self) -> (char, Style) {
        match self {
            Cell::Blank => (' ', Style::default()),
            Cell::Full => (' ', Style::default().add_modifier(Modifier::Reversed)),
            Cell::Upper => ('▀', Style::default().fg(BLOCK_INK)),
            Cell::Lower => ('▄', Style::default().fg(BLOCK_INK)),
            Cell::UpperJoined => ('▄', Style::default().add_modifier(Modifier::Reversed)),
        }
    }
}

/// Snaps strokes to cells in the way that looks best. Moves them down by a pixel if
/// that helps and does not take another row of cells.
fn snap_best(bitmap: &Bitmap) -> Vec<Vec<Cell>> {
    let is_last_row_blank = bitmap.last().is_some_and(|row| !row.contains(&true));
    let has_room = is_last_row_blank || bitmap.len() % 2 == 1;
    [(0, true), (0, false), (1, true), (1, false)]
        .into_iter()
        .filter(|(offset, _)| *offset == 0 || has_room)
        .map(|(offset, snap_down)| snap(bitmap, offset, snap_down))
        .min_by_key(|(_, badness)| *badness)
        .map(|(cells, _)| cells)
        .unwrap_or_default()
}

/// Draws every pixel as it is. Ends of vertical strokes are extended to whole cells.
fn exact(bitmap: &Bitmap) -> Vec<Vec<Cell>> {
    let width = bitmap.first().map_or(0, Vec::len);
    let blank = vec![false; width];
    (0..bitmap.len().div_ceil(2))
        .map(|row| {
            // Pixel rows, starting one above the cells.
            let at = |dy: usize| {
                let y = (row * 2 + dy).checked_sub(1);
                y.and_then(|y| bitmap.get(y)).unwrap_or(&blank)
            };
            let [above, upper, lower, below] = [at(0), at(1), at(2), at(3)];
            let mut cells: Vec<Cell> = (0..width)
                .map(|x| match (upper[x], lower[x]) {
                    (true, true) => Cell::Full,
                    (false, false) => Cell::Blank,
                    (false, true) => Cell::Lower,
                    (true, false) if above[x] => Cell::UpperJoined,
                    (true, false) => Cell::Upper,
                })
                .collect();

            let mut start = 0;
            for run in upper.chunk_by(|left, right| left == right) {
                let columns = start..start + run.len();
                start = columns.end;
                let ends = |x: usize| above[x] && !lower[x] && !below[x];
                if run[0] && columns.clone().all(ends) {
                    cells[columns].fill(Cell::Full);
                }
            }
            cells
        })
        .collect()
}

/// Returns rows of cells, starting `offset` pixels above the bitmap, and how bad they look: how many
/// pixels changed, and how many cells may be misaligned.
fn snap(bitmap: &Bitmap, offset: usize, snap_down: bool) -> (Vec<Vec<Cell>>, usize) {
    let width = bitmap.first().map_or(0, Vec::len);
    let blank = vec![false; width];
    let mut badness = 0;
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    for row in 0..bitmap.len().div_ceil(2) {
        // Pixel rows, starting two above the cells.
        let at = |dy: usize| {
            let y = (row * 2 + dy).checked_sub(offset + 2);
            y.and_then(|y| bitmap.get(y)).unwrap_or(&blank)
        };
        let [two_above, above, upper, lower, below] = [at(0), at(1), at(2), at(3), at(4)];
        let mut cells: Vec<Cell> = (0..width)
            .map(|x| {
                Cell::new(
                    above[x],
                    upper[x],
                    lower[x],
                    below[x],
                    two_above[x],
                    snap_down,
                )
            })
            .collect();

        let is_joined_above = |x: usize| {
            let is_filled = rows.last().is_some_and(|row| row[x].pixels().1);
            above[x] || is_filled
        };
        fill_strokes(&mut cells, upper, Cell::Upper, above, |x| below[x]);
        fill_strokes(&mut cells, lower, Cell::Lower, below, is_joined_above);

        for (x, cell) in cells.iter().enumerate() {
            let pixels = cell.pixels();
            badness += usize::from(pixels.0 != upper[x]) + usize::from(pixels.1 != lower[x]);
            badness += if pixels.0 == pixels.1 {
                0
            } else {
                HALF_BADNESS
            };
        }
        rows.push(cells);
    }
    (rows, badness)
}

/// Keeps thin horizontal strokes in a row of pixels in one piece, and makes them fill their cells so
/// that they line up with other strokes, unless that would join them to one.
///
/// `half` is the cell for a thin stroke in this row of pixels, and `beside` is the next row of
/// pixels in a neighboring cell, where other parts of the stroke may continue.
fn fill_strokes(
    cells: &mut [Cell],
    pixels: &[bool],
    half: Cell,
    beside: &[bool],
    is_joined: impl Fn(usize) -> bool,
) {
    let mut start = 0;
    for run in pixels.chunk_by(|left, right| left == right) {
        let columns = start..start + run.len();
        start = columns.end;
        let thin: Vec<usize> = columns.clone().filter(|x| cells[*x] == half).collect();
        if !run[0] || thin.is_empty() {
            continue;
        }

        // Decided for a whole stroke at once, so that it is equally thick everywhere.
        let joined = thin.iter().filter(|x| is_joined(**x)).count();
        let is_tick = run.len() == 1 && !beside[columns.start];
        if joined * 3 <= thin.len() && !is_tick {
            thin.iter().for_each(|x| cells[*x] = Cell::Full);
        }
        // Strokes that start or end at this one must not interrupt it.
        let interrupted: Vec<usize> = columns.filter(|x| cells[*x] == Cell::Blank).collect();
        if interrupted.len() < thin.len() {
            let cell = cells[thin[0]];
            interrupted.iter().for_each(|x| cells[*x] = cell);
        }
    }
}

fn styled_line(cells: &[Cell]) -> Line {
    Line::from_iter(cells.chunk_by(|left, right| left == right).map(|run| {
        let (symbol, style) = run[0].symbol();
        Span::styled(symbol.to_string().repeat(run.len()), style)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(text: &str, max_width: usize, max_height: usize) -> (usize, usize) {
        let lines = render(text, max_width, max_height).unwrap();
        let width = lines[0].width();
        assert!(lines.iter().all(|line| line.width() == width));
        (width, lines.len())
    }

    #[test]
    fn strokes_have_contrast() {
        // In a mincho 十 the horizontal stroke is thinner than the vertical one.
        let font = &FONT_28;
        let glyph = font.glyph('十').unwrap();
        let in_column = |x| (0..font.height()).filter(|y| glyph.is_set(x, *y)).count();
        let in_row = |y| (0..glyph.width).filter(|x| glyph.is_set(*x, y)).count();
        let horizontal_thickness = in_column(glyph.width / 4);
        let vertical_thickness = in_row(font.height() * 3 / 4);
        assert!(horizontal_thickness > 0);
        assert!(vertical_thickness > horizontal_thickness);
    }

    /// Snaps a column of pixels, given from top to bottom.
    fn snap_column(pixels: &str, snap_down: bool) -> Vec<Cell> {
        let bitmap = pixels.chars().map(|pixel| vec![pixel == '#']).collect();
        snap(&bitmap, 0, snap_down).0.concat()
    }

    #[test]
    fn strokes_are_snapped_to_whole_cells() {
        use Cell::{Blank, Full};
        assert_eq!(snap_column("..####", true), [Blank, Full, Full]);
        assert_eq!(snap_column("..###.", true), [Blank, Full, Full]);
        assert_eq!(snap_column(".####.", true), [Blank, Full, Full]);
        assert_eq!(snap_column(".####.", false), [Full, Full, Blank]);
    }

    #[test]
    fn radicals_without_a_character_are_drawn() {
        let mut drawings: Vec<String> = Vec::new();
        for slug in RADICALS {
            let text = radical(slug).expect("radical");
            for font in FONTS {
                assert!(font.glyphs(&text).is_some(), "{slug}");
            }
            let drawing = format!("{:?}", render(&text, 60, 30).expect("drawing"));
            assert!(!drawings.contains(&drawing), "{slug}");
            drawings.push(drawing);
        }
        assert_eq!(radical("worm-8786"), None);
    }

    #[test]
    fn small_fonts_are_drawn_exactly() {
        use Cell::{Blank, Full, Lower, Upper, UpperJoined};
        let column = |pixels: &str| {
            let bitmap = pixels.chars().map(|pixel| vec![pixel == '#']).collect();
            exact(&bitmap).concat()
        };
        assert_eq!(column("#..#"), [Upper, Lower]);
        assert_eq!(column(".##.##"), [Lower, UpperJoined, Full]);
        assert_eq!(column("####"), [Full, Full]);
        assert_eq!(column("...."), [Blank, Blank]);
        // The end of a stroke.
        assert_eq!(column("###..."), [Full, Full, Blank]);
    }

    #[test]
    fn thin_strokes_are_kept() {
        use Cell::{Blank, Full, Lower, Upper};
        assert_eq!(snap_column("..#...", true), [Blank, Upper, Blank]);
        assert_eq!(snap_column("...#..", true), [Blank, Lower, Blank]);
        // Two pixels in different cells, directly above another stroke.
        assert_eq!(snap_column(".##.##", true)[..2], [Blank, Full]);
        for snap_down in [true, false] {
            for pixels in [".##...", ".##.##", ".##.#.", "##.##."] {
                let inked = snap_column(pixels, snap_down);
                assert!(inked.contains(&Full), "{pixels} {snap_down}");
            }
        }
    }

    #[test]
    fn thin_lines_are_drawn_in_one_piece() {
        // A thin line that a thick vertical stroke starts from, like in 元.
        let drawing = |rows: [&str; 4]| -> Bitmap {
            rows.iter()
                .map(|row| row.chars().map(|pixel| pixel == '#').collect())
                .collect()
        };
        let bitmap = drawing(["........", "########", "...##...", "...##..."]);
        for snap_down in [true, false] {
            let rows = snap(&bitmap, 0, snap_down).0;
            assert_eq!(rows[0], [Cell::Full; 8], "{snap_down}");
        }

        // Two lines that thicker ones would join.
        let bitmap = drawing(["########", "........", "########", "........"]);
        let rows = snap(&bitmap, 0, true).0;
        assert_eq!(rows[0], [Cell::Upper; 8]);
    }

    #[test]
    fn picks_the_most_detailed_font_that_fits() {
        assert_eq!(size("売", 48, 23), (48, 23));
        assert_eq!(size("売", 46, 23), (46, 23));
        assert_eq!(size("売", 48, 22), (28, 14));
        assert_eq!(size("売", 80, 12), (20, 10));
        assert_eq!(size("南東", 118, 24).1, 24);
        assert_eq!(size("南東", 76, 20), (58, 14));
        assert_eq!(size("南東", 48, 23), (41, 10));
    }

    #[test]
    fn narrow_characters_are_as_close_as_kanji() {
        // Blank columns between the ink of two neighboring characters.
        let gap = |pair: &str, font: &Font| {
            let glyphs = font.glyphs(pair).unwrap();
            let is_inked = |glyph: &Glyph, x: usize| (0..font.height()).any(|y| glyph.is_set(x, y));
            let right = (0..glyphs[0].width)
                .rev()
                .take_while(|x| !is_inked(&glyphs[0], *x));
            let left = (0..glyphs[1].width).take_while(|x| !is_inked(&glyphs[1], *x));
            right.count() + font.spacing() + left.count()
        };
        for font in FONTS {
            let kanji = gap("下町", font);
            for pair in ["足り", "りる"] {
                // Kanji differ by a pixel or so among themselves.
                assert!(gap(pair, font) <= kanji + 1, "{pair} {}", font.height());
            }
        }
    }

    #[test]
    fn wraps_to_avoid_the_least_detailed_font() {
        // Three characters fit on one line of the 20-pixel font.
        assert_eq!(size("輪輪輪", 76, 19), (62, 10));
        // Six do not, so they are split if there is room.
        let (width, height) = size("いますぐ輪廻", 76, 23);
        assert!(width <= 76 && height > 14);
        assert!(render("いますぐ輪廻", 76, 5).is_none());
    }

    #[test]
    fn images_are_scaled_sharply_when_they_can_be() {
        let image = image("輪", 1, (400, 200), (300, 150)).unwrap();
        assert_eq!((image.width, image.height), (400, 200));
        // The 48-pixel font, three times as large.
        assert!(image.pixels.iter().all(|pixel| [0, 255].contains(pixel)));
        let inked_rows = (0..200).filter(|y| (0..400).any(|x| image.get(x, *y) > 0));
        let (first, last) = (inked_rows.clone().min().unwrap(), inked_rows.max().unwrap());
        assert!((100..144).contains(&(last - first)));
        assert!(first >= 25 && last < 175);

        // Shrunk, with pixels that are partly covered.
        let image = super::image("輪", 1, (40, 20), (20, 10)).unwrap();
        assert!(image.pixels.iter().any(|pixel| ![0, 255].contains(pixel)));
        assert!(super::image("輪\u{1f600}", 1, (40, 20), (20, 10)).is_none());
    }

    #[test]
    fn falls_back_when_text_cannot_be_drawn() {
        assert!(render("", 80, 24).is_none());
        assert!(render("輪", 13, 24).is_none());
        assert!(render("輪", 80, 6).is_none());
        assert!(render("輪\u{1f600}", 80, 24).is_none());
    }

    #[test]
    fn fonts_are_well_formed_and_cover_japanese_text() {
        for font in FONTS {
            let record_size = GLYPH_HEADER + font.height() * font.row_bytes();
            assert_eq!((font.0.len() - FILE_HEADER) % record_size, 0);
            for character in
                "々〜ーヶ〇𠮟剥頬塡氵艹忄䦰丨亅あがっゃァヴAz09㑒㦮丆业兑堇龷龸龹𠃌".chars()
            {
                assert!(font.glyph(character).is_some(), "missing {character}");
            }
        }
    }
}

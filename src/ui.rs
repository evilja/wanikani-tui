//! Drawing with tui_ir: rectangles, styles, borders, wrapped text and layouts.
//!
//! Screens are drawn into a `Frame`, which turns everything into tui_ir instructions. Later
//! instructions draw over earlier ones, and nothing is written outside the frame. The instructions
//! run on ncurses in the app, and on a `Grid` of text in tests.

use std::fmt;
use std::ops::BitOr;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::tui_ir::{ColorIntegerSize, Execute, UI};

/// A color of the 256-color palette, or the terminal's own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Color {
    #[default]
    Reset,
    Red,
    Green,
    Yellow,
    Magenta,
    Cyan,
    Gray,
    DarkGray,
    LightMagenta,
    Indexed(u8),
}

impl Color {
    /// The palette index, or `None` for the terminal's own color.
    pub fn index(self) -> Option<u8> {
        Some(match self {
            Color::Reset => return None,
            Color::Red => 1,
            Color::Green => 2,
            Color::Yellow => 3,
            Color::Magenta => 5,
            Color::Cyan => 6,
            Color::Gray => 7,
            Color::DarkGray => 8,
            Color::LightMagenta => 13,
            Color::Indexed(index) => index,
        })
    }

    fn encode(self) -> ColorIntegerSize {
        self.index()
            .map_or(0, |index| ColorIntegerSize::from(index) + 1)
    }

    fn decode(bits: ColorIntegerSize) -> Self {
        match bits & 0x1ff {
            0 => Color::Reset,
            index => Color::Indexed((index - 1) as u8),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Modifier {
    Bold,
    Reversed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub reversed: bool,
}

const FG_SHIFT: u32 = 0;
const BG_SHIFT: u32 = 9;
const BOLD_BIT: ColorIntegerSize = 1 << 18;
const REVERSED_BIT: ColorIntegerSize = 1 << 19;

impl Style {
    pub fn fg(mut self, color: Color) -> Self {
        self.fg = color;
        self
    }

    pub fn bg(mut self, color: Color) -> Self {
        self.bg = color;
        self
    }

    pub fn add_modifier(mut self, modifier: Modifier) -> Self {
        match modifier {
            Modifier::Bold => self.bold = true,
            Modifier::Reversed => self.reversed = true,
        }
        self
    }

    /// `other` drawn over this style: its colors replace these unless they are `Reset`.
    pub fn patch(self, other: Style) -> Self {
        Style {
            fg: if other.fg == Color::Reset {
                self.fg
            } else {
                other.fg
            },
            bg: if other.bg == Color::Reset {
                self.bg
            } else {
                other.bg
            },
            bold: self.bold || other.bold,
            reversed: self.reversed || other.reversed,
        }
    }

    /// Packs the style into tui_ir's color number.
    pub fn encode(self) -> ColorIntegerSize {
        let mut bits = self.fg.encode() << FG_SHIFT | self.bg.encode() << BG_SHIFT;
        if self.bold {
            bits |= BOLD_BIT;
        }
        if self.reversed {
            bits |= REVERSED_BIT;
        }
        bits
    }

    pub fn decode(bits: ColorIntegerSize) -> Self {
        Style {
            fg: Color::decode(bits >> FG_SHIFT),
            bg: Color::decode(bits >> BG_SHIFT),
            bold: bits & BOLD_BIT != 0,
            reversed: bits & REVERSED_BIT != 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub const fn new(x: u16, y: u16, width: u16, height: u16) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(&self) -> u16 {
        self.x.saturating_add(self.width)
    }

    pub fn bottom(&self) -> u16 {
        self.y.saturating_add(self.height)
    }

    fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Shrinks the rectangle by `horizontal` columns and `vertical` rows on each side.
    fn shrink(&self, horizontal: u16, vertical: u16) -> Rect {
        let width = self.width.saturating_sub(horizontal.saturating_mul(2));
        let height = self.height.saturating_sub(vertical.saturating_mul(2));
        Rect {
            x: self.x.saturating_add(horizontal).min(self.right()),
            y: self.y.saturating_add(vertical).min(self.bottom()),
            width,
            height,
        }
    }

    fn intersection(&self, other: Rect) -> Rect {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        Rect::new(x, y, right.saturating_sub(x), bottom.saturating_sub(y))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constraint {
    Length(u16),
    /// At least this much, and what is left over.
    Min(u16),
    Percentage(u16),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    Vertical,
    Horizontal,
}

/// Splits a rectangle into rows or columns.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    direction: Direction,
    constraints: Vec<Constraint>,
    horizontal_margin: u16,
    vertical_margin: u16,
}

impl Layout {
    pub fn vertical(constraints: impl IntoIterator<Item = Constraint>) -> Self {
        Self::default().constraints(constraints)
    }

    pub fn horizontal(constraints: impl IntoIterator<Item = Constraint>) -> Self {
        Self::default()
            .direction(Direction::Horizontal)
            .constraints(constraints)
    }

    pub fn direction(mut self, direction: Direction) -> Self {
        self.direction = direction;
        self
    }

    pub fn constraints(mut self, constraints: impl IntoIterator<Item = Constraint>) -> Self {
        self.constraints = constraints.into_iter().collect();
        self
    }

    pub fn margin(mut self, margin: u16) -> Self {
        self.horizontal_margin = margin;
        self.vertical_margin = margin;
        self
    }

    pub fn horizontal_margin(mut self, margin: u16) -> Self {
        self.horizontal_margin = margin;
        self
    }

    pub fn split(&self, area: Rect) -> Vec<Rect> {
        let area = area.shrink(self.horizontal_margin, self.vertical_margin);
        let total = match self.direction {
            Direction::Vertical => area.height,
            Direction::Horizontal => area.width,
        };
        let mut start = 0;
        sizes(total, &self.constraints)
            .into_iter()
            .map(|size| {
                let rect = match self.direction {
                    Direction::Vertical => Rect::new(area.x, area.y + start, area.width, size),
                    Direction::Horizontal => Rect::new(area.x + start, area.y, size, area.height),
                };
                start += size;
                rect
            })
            .collect()
    }

    pub fn areas<const N: usize>(&self, area: Rect) -> [Rect; N] {
        self.split(area)
            .try_into()
            .expect("there is an area for each constraint")
    }
}

/// Gives each constraint its size, taking from the last ones if there is not enough room, and
/// giving what is left to those with a minimum, or else to the last.
fn sizes(total: u16, constraints: &[Constraint]) -> Vec<u16> {
    let mut sizes: Vec<u16> = constraints
        .iter()
        .map(|constraint| match *constraint {
            Constraint::Length(length) | Constraint::Min(length) => length,
            Constraint::Percentage(percent) => (u32::from(total) * u32::from(percent) / 100) as u16,
        })
        .collect();
    let used: u32 = sizes.iter().map(|size| u32::from(*size)).sum();
    if used > u32::from(total) {
        let mut excess = used - u32::from(total);
        for size in sizes.iter_mut().rev() {
            let taken = excess.min(u32::from(*size));
            *size -= taken as u16;
            excess -= taken;
        }
        return sizes;
    }
    let left = total - used as u16;
    let growing: Vec<usize> = constraints
        .iter()
        .enumerate()
        .filter(|(_, constraint)| matches!(constraint, Constraint::Min(_)))
        .map(|(index, _)| index)
        .collect();
    match growing.as_slice() {
        [] => {
            if let Some(last) = sizes.last_mut() {
                *last += left;
            }
        }
        growing => {
            let share = left / growing.len() as u16;
            for index in growing {
                sizes[*index] += share;
            }
            sizes[*growing.last().expect("not empty")] += left % growing.len() as u16;
        }
    }
    sizes
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Alignment {
    #[default]
    Left,
    Center,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub content: String,
    pub style: Style,
}

impl Span {
    pub fn raw(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            style: Style::default(),
        }
    }

    pub fn styled(content: impl Into<String>, style: Style) -> Self {
        Self {
            content: content.into(),
            style,
        }
    }

    pub fn width(&self) -> usize {
        self.content.width()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub spans: Vec<Span>,
    pub style: Style,
    pub alignment: Option<Alignment>,
}

impl Line {
    pub fn styled(content: impl Into<String>, style: Style) -> Self {
        Self {
            spans: vec![Span::raw(content)],
            style,
            alignment: None,
        }
    }

    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    pub fn centered(mut self) -> Self {
        self.alignment = Some(Alignment::Center);
        self
    }

    pub fn push_span(&mut self, span: Span) {
        self.spans.push(span);
    }

    pub fn width(&self) -> usize {
        self.spans.iter().map(Span::width).sum()
    }
}

impl fmt::Display for Line {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.spans
            .iter()
            .try_for_each(|span| formatter.write_str(&span.content))
    }
}

impl From<&str> for Line {
    fn from(content: &str) -> Self {
        Line::from(vec![Span::raw(content)])
    }
}

impl From<String> for Line {
    fn from(content: String) -> Self {
        Line::from(vec![Span::raw(content)])
    }
}

impl From<Vec<Span>> for Line {
    fn from(spans: Vec<Span>) -> Self {
        Self {
            spans,
            ..Self::default()
        }
    }
}

impl FromIterator<Span> for Line {
    fn from_iter<T: IntoIterator<Item = Span>>(spans: T) -> Self {
        Line::from(spans.into_iter().collect::<Vec<_>>())
    }
}

/// Wraps `line` at spaces, or within words that are too long, into lines of at most `width`.
/// Spaces at the start of wrapped lines are left out.
pub fn wrap(line: &Line, width: usize) -> Vec<Line> {
    let width = width.max(1);
    // Words with the spaces before them, as styled pieces.
    let mut words: Vec<Vec<(String, Style)>> = vec![Vec::new()];
    for span in &line.spans {
        for grapheme in span.content.graphemes(true) {
            let is_space = grapheme.chars().all(char::is_whitespace);
            let last = words.last().expect("there is a word");
            let ends_word = last
                .last()
                .is_some_and(|(previous, _)| !previous.chars().all(char::is_whitespace));
            if is_space && ends_word {
                words.push(Vec::new());
            }
            words
                .last_mut()
                .expect("there is a word")
                .push((grapheme.to_string(), span.style));
        }
    }

    let mut rows: Vec<Vec<(String, Style)>> = vec![Vec::new()];
    let mut used = 0;
    for word in words {
        let word_width: usize = word.iter().map(|(text, _)| text.width()).sum();
        let fits = used + word_width <= width;
        let row = rows.last_mut().expect("there is a row");
        if fits || (used == 0 && word_width <= width) {
            used += word_width;
            row.extend(word);
            continue;
        }
        // Starts a new row without the spaces, splitting the word if it is too long.
        let mut pieces = word
            .into_iter()
            .skip_while(|(text, _)| text.chars().all(char::is_whitespace))
            .peekable();
        if used > 0 && pieces.peek().is_some() {
            rows.push(Vec::new());
            used = 0;
        }
        for (text, style) in pieces {
            let piece_width = text.width();
            if used + piece_width > width && used > 0 {
                rows.push(Vec::new());
                used = 0;
            }
            used += piece_width;
            rows.last_mut().expect("there is a row").push((text, style));
        }
    }
    rows.into_iter()
        .map(|row| Line {
            spans: row
                .into_iter()
                .map(|(text, style)| Span::styled(text, style))
                .collect(),
            style: line.style,
            alignment: line.alignment,
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Borders(u8);

impl Borders {
    pub const NONE: Borders = Borders(0);
    pub const TOP: Borders = Borders(1);
    pub const RIGHT: Borders = Borders(2);
    pub const BOTTOM: Borders = Borders(4);
    pub const LEFT: Borders = Borders(8);
    pub const ALL: Borders = Borders(15);

    fn has(self, other: Borders) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Borders {
    type Output = Borders;

    fn bitor(self, other: Borders) -> Borders {
        Borders(self.0 | other.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BorderType {
    #[default]
    Plain,
    Rounded,
    Thick,
}

impl BorderType {
    /// Horizontal, vertical, and the corners from top left to bottom right.
    fn symbols(self) -> [&'static str; 6] {
        match self {
            BorderType::Plain => ["─", "│", "┌", "┐", "└", "┘"],
            BorderType::Rounded => ["─", "│", "╭", "╮", "╰", "╯"],
            BorderType::Thick => ["━", "┃", "┏", "┓", "┗", "┛"],
        }
    }
}

/// A frame around an area, with titles in its top and bottom borders.
#[derive(Clone, Debug, Default)]
pub struct Block {
    borders: Borders,
    border_type: BorderType,
    border_style: Style,
    /// Whether the borders keep the terminal's colors instead of the style of what they surround.
    plain_border: bool,
    title: Option<Line>,
    title_bottom: Option<Line>,
}

impl Block {
    pub fn borders(mut self, borders: Borders) -> Self {
        self.borders = borders;
        self
    }

    pub fn border_type(mut self, border_type: BorderType) -> Self {
        self.border_type = border_type;
        self
    }

    pub fn border_style(mut self, style: Style) -> Self {
        self.border_style = style;
        self
    }

    pub fn plain_border(mut self) -> Self {
        self.plain_border = true;
        self
    }

    pub fn title(mut self, title: impl Into<Line>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn title_bottom(mut self, title: impl Into<Line>) -> Self {
        self.title_bottom = Some(title.into());
        self
    }

    /// The area inside the borders.
    pub fn inner(&self, area: Rect) -> Rect {
        let has = |border| u16::from(self.borders.has(border));
        let left = has(Borders::LEFT).min(area.width);
        let top = has(Borders::TOP).min(area.height);
        Rect::new(
            area.x + left,
            area.y + top,
            area.width.saturating_sub(left + has(Borders::RIGHT)),
            area.height.saturating_sub(top + has(Borders::BOTTOM)),
        )
    }

    /// Draws the borders and titles over `style`, the style of the area.
    fn draw(&self, frame: &mut Frame, area: Rect, style: Style) {
        if area.is_empty() {
            return;
        }
        let border_style = if self.plain_border {
            Style::default()
        } else {
            style.patch(self.border_style)
        };
        let [
            horizontal,
            vertical,
            top_left,
            top_right,
            bottom_left,
            bottom_right,
        ] = self.border_type.symbols();
        let (left, right) = (area.x, area.right() - 1);
        let (top, bottom) = (area.y, area.bottom() - 1);
        if self.borders.has(Borders::TOP) {
            frame.repeat_x(left, top, horizontal, border_style, area.width);
        }
        if self.borders.has(Borders::BOTTOM) {
            frame.repeat_x(left, bottom, horizontal, border_style, area.width);
        }
        if self.borders.has(Borders::LEFT) {
            frame.repeat_y(left, top, vertical, border_style, area.height);
        }
        if self.borders.has(Borders::RIGHT) {
            frame.repeat_y(right, top, vertical, border_style, area.height);
        }
        let corners = [
            (Borders::TOP | Borders::LEFT, left, top, top_left),
            (Borders::TOP | Borders::RIGHT, right, top, top_right),
            (Borders::BOTTOM | Borders::LEFT, left, bottom, bottom_left),
            (
                Borders::BOTTOM | Borders::RIGHT,
                right,
                bottom,
                bottom_right,
            ),
        ];
        for (borders, x, y, symbol) in corners {
            if self.borders.has(borders) {
                frame.print(x, y, symbol, border_style, x + 1);
            }
        }

        // Titles start after the corner and stop before the other one, and are drawn over the
        // border, so a plain border keeps them off the background too.
        let start = left + u16::from(self.borders.has(Borders::LEFT));
        let end = area.right() - u16::from(self.borders.has(Borders::RIGHT));
        for (title, y) in [(&self.title, top), (&self.title_bottom, bottom)] {
            if let Some(title) = title {
                frame.print_line(start, y, title, border_style, end);
            }
        }
    }
}

/// Text to draw as an image over an area, on terminals that can show images. The area's own cells
/// are drawn as well, as the image's background.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub text: String,
    /// How many lines the text is split into.
    pub lines: usize,
    /// How many rows of cells the text takes, in the middle of the area.
    pub rows: u16,
    pub ink: Color,
    pub background: Color,
}

/// A picture and where it is, without the rows that were drawn over later.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placed {
    pub area: Rect,
    /// The area before anything was drawn over it, to center the picture as if nothing were.
    pub full: Rect,
    pub picture: Picture,
}

/// Lines of text in an area, wrapped or cut off at its edge.
#[derive(Clone, Debug, Default)]
pub struct Paragraph {
    lines: Vec<Line>,
    style: Style,
    alignment: Alignment,
    wrap: bool,
    block: Option<Block>,
    picture: Option<Picture>,
}

pub trait IntoLines {
    fn into_lines(self) -> Vec<Line>;
}

impl IntoLines for Vec<Line> {
    fn into_lines(self) -> Vec<Line> {
        self
    }
}

impl IntoLines for Line {
    fn into_lines(self) -> Vec<Line> {
        vec![self]
    }
}

impl IntoLines for &str {
    fn into_lines(self) -> Vec<Line> {
        self.lines().map(Line::from).collect()
    }
}

impl IntoLines for String {
    fn into_lines(self) -> Vec<Line> {
        self.as_str().into_lines()
    }
}

impl Paragraph {
    pub fn new(lines: impl IntoLines) -> Self {
        Self {
            lines: lines.into_lines(),
            ..Self::default()
        }
    }

    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    pub fn alignment(mut self, alignment: Alignment) -> Self {
        self.alignment = alignment;
        self
    }

    /// Wraps the lines at spaces, leaving out spaces at the start of wrapped lines.
    pub fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }

    pub fn block(mut self, block: Block) -> Self {
        self.block = Some(block);
        self
    }

    /// Shows `picture` over the area inside the block, on terminals that can.
    pub fn picture(mut self, picture: Picture) -> Self {
        self.picture = Some(picture);
        self
    }
}

pub trait Widget {
    fn render(self, area: Rect, frame: &mut Frame);
}

impl Widget for Paragraph {
    fn render(self, area: Rect, frame: &mut Frame) {
        if self.style != Style::default() {
            frame.fill(area, self.style);
        }
        let inner = match &self.block {
            Some(block) => {
                block.draw(frame, area, self.style);
                block.inner(area)
            }
            None => area,
        };
        if inner.is_empty() {
            return;
        }
        let lines = if self.wrap {
            self.lines
                .iter()
                .flat_map(|line| wrap(line, inner.width.into()))
                .collect()
        } else {
            self.lines
        };
        for (line, y) in lines.iter().zip(inner.y..inner.bottom()) {
            let width = line.width().min(inner.width.into()) as u16;
            let x = match line.alignment.unwrap_or(self.alignment) {
                Alignment::Left => inner.x,
                Alignment::Center => inner.x + (inner.width - width) / 2,
            };
            frame.print_line(x, y, line, self.style, inner.right());
        }
        if let Some(picture) = self.picture {
            frame.place(inner, picture);
        }
    }
}

impl Widget for Block {
    fn render(self, area: Rect, frame: &mut Frame) {
        self.draw(frame, area, Style::default());
    }
}

/// Empties an area, to draw something on top of what is there.
pub struct Clear;

impl Widget for Clear {
    fn render(self, area: Rect, frame: &mut Frame) {
        frame.fill(area, Style::default());
    }
}

/// A screen being drawn, as tui_ir instructions.
pub struct Frame {
    ui: UI<()>,
    area: Rect,
    pictures: Vec<Placed>,
}

impl Frame {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            ui: UI::new(width.into(), height.into()),
            area: Rect::new(0, 0, width, height),
            pictures: Vec::new(),
        }
    }

    pub fn area(&self) -> Rect {
        self.area
    }

    /// Shows `picture` over `area`, on terminals that can. What is drawn over it later hides its
    /// rows from there down.
    pub fn place(&mut self, area: Rect, picture: Picture) {
        let area = area.intersection(self.area);
        if !area.is_empty() {
            self.pictures.push(Placed {
                area,
                full: area,
                picture,
            });
        }
    }

    /// The pictures that can still be seen.
    pub fn take_pictures(&mut self) -> Vec<Placed> {
        let mut pictures = std::mem::take(&mut self.pictures);
        pictures.retain(|placed| !placed.area.is_empty());
        pictures
    }

    /// Hides the rows of pictures from where `area` is drawn over them.
    fn cover(&mut self, area: Rect) {
        for placed in &mut self.pictures {
            if !placed.area.intersection(area).is_empty() {
                let visible = area.y.saturating_sub(placed.area.y);
                placed.area.height = placed.area.height.min(visible);
            }
        }
    }

    pub fn render_widget(&mut self, widget: impl Widget, area: Rect) {
        widget.render(area.intersection(self.area), self);
    }

    /// Fills an area with spaces in `style`.
    pub fn fill(&mut self, area: Rect, style: Style) {
        let area = area.intersection(self.area);
        if !area.is_empty() {
            self.cover(area);
            let (x, y) = (area.x.into(), area.y.into());
            let (width, height) = (area.width.into(), area.height.into());
            self.ui
                .inject_simyx(x, y, " ", style.encode(), height, width);
        }
    }

    fn repeat_x(&mut self, x: u16, y: u16, symbol: &str, style: Style, count: u16) {
        let count = count.min(self.area.right().saturating_sub(x));
        if y < self.area.bottom() && count > 0 {
            self.cover(Rect::new(x, y, count, 1));
            self.ui
                .inject_simx(x.into(), y.into(), symbol, style.encode(), count.into());
        }
    }

    fn repeat_y(&mut self, x: u16, y: u16, symbol: &str, style: Style, count: u16) {
        let count = count.min(self.area.bottom().saturating_sub(y));
        if x < self.area.right() && count > 0 {
            self.cover(Rect::new(x, y, 1, count));
            self.ui
                .inject_simy(x.into(), y.into(), symbol, style.encode(), count.into());
        }
    }

    /// Writes `text` at `x` and `y`, cut off before `end` and the edge of the frame. Returns
    /// where it ended.
    pub fn print(&mut self, x: u16, y: u16, text: &str, style: Style, end: u16) -> u16 {
        let end = end.min(self.area.right());
        if y >= self.area.bottom() || x >= end {
            return x;
        }
        let mut fitting = String::new();
        let mut right = x;
        for grapheme in text.graphemes(true) {
            let grapheme = if grapheme.chars().any(char::is_control) {
                " "
            } else {
                grapheme
            };
            let width = grapheme.width() as u16;
            if right + width > end {
                break;
            }
            fitting.push_str(grapheme);
            right += width;
        }
        if !fitting.is_empty() {
            self.cover(Rect::new(x, y, right - x, 1));
            self.ui
                .inject_si(x.into(), y.into(), &fitting, style.encode());
        }
        right
    }

    /// Writes the spans of `line` over `style`. Returns where it ended.
    pub fn print_line(&mut self, x: u16, y: u16, line: &Line, style: Style, end: u16) -> u16 {
        let style = style.patch(line.style);
        line.spans.iter().fold(x, |x, span| {
            self.print(x, y, &span.content, style.patch(span.style), end)
        })
    }

    /// Runs the instructions on a terminal.
    pub fn draw<I, E: Execute<I>>(mut self, interface: &mut I) {
        self.ui.draw::<I, E>(interface);
    }
}

/// Text drawn by tui_ir in tests, cell by cell.
#[cfg(test)]
pub struct Grid {
    width: usize,
    height: usize,
    /// The grapheme of each cell, empty after a wide one, and its style.
    cells: Vec<(String, Style)>,
    cursor: (usize, usize),
}

#[cfg(test)]
impl Grid {
    pub fn draw(frame: Frame) -> Self {
        let area = frame.area();
        let (width, height) = (area.width.into(), area.height.into());
        let mut grid = Self {
            width,
            height,
            cells: vec![(" ".to_string(), Style::default()); width * height],
            cursor: (0, 0),
        };
        frame.draw::<Grid, Grid>(&mut grid);
        grid
    }

    pub fn style(&self, x: usize, y: usize) -> Style {
        self.cells[y * self.width + x].1
    }

    /// The text, with reversed cells as full or inverted blocks and wide characters followed by a
    /// space.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for row in self.cells.chunks(self.width.max(1)) {
            for (symbol, style) in row {
                text.push_str(match (style.reversed, symbol.as_str()) {
                    (_, "") => " ",
                    (true, " ") => "█",
                    (true, "▀") => "▄",
                    (true, "▄") => "▀",
                    (_, symbol) => symbol,
                });
            }
            text.push('\n');
        }
        text
    }

    fn set(&mut self, x: usize, y: usize, symbol: &str, style: Style) {
        let index = y * self.width + x;
        // Overwriting half of a wide character leaves a space in the other half.
        if self.cells[index].0.is_empty() && x > 0 {
            self.cells[index - 1].0 = " ".to_string();
        }
        if self.cells[index].0.width() == 2 && x + 1 < self.width {
            self.cells[index + 1].0 = " ".to_string();
        }
        self.cells[index] = (symbol.to_string(), style);
    }
}

#[cfg(test)]
impl Execute<Grid> for Grid {
    fn cursor(x: usize, y: usize, grid: &mut Grid) {
        grid.cursor = (x, y);
    }

    fn blob(ptr: *const u8, len: usize, color: ColorIntegerSize, grid: &mut Grid) {
        // tui_ir hands over the bytes of a string it was given.
        let text = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) };
        let style = Style::decode(color);
        for grapheme in text.graphemes(true) {
            let (x, y) = grid.cursor;
            let width = grapheme.width();
            if y >= grid.height || x + width > grid.width || width == 0 {
                break;
            }
            grid.set(x, y, grapheme, style);
            if width == 2 {
                grid.set(x + 1, y, "", style);
            }
            grid.cursor.0 += width;
        }
    }

    fn flush(_grid: &mut Grid) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_fit_in_a_color_number() {
        let style = Style::default()
            .fg(Color::Indexed(255))
            .bg(Color::Red)
            .add_modifier(Modifier::Bold);
        assert_eq!(Style::decode(style.encode()), style.bg(Color::Indexed(1)));
        assert_eq!(Style::decode(Style::default().encode()), Style::default());
        let reversed = Style::default().add_modifier(Modifier::Reversed);
        assert_eq!(Style::decode(reversed.encode()), reversed);
    }

    #[test]
    fn layouts_share_out_the_space() {
        let area = Rect::new(0, 0, 81, 10);
        let halves = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]);
        let widths: Vec<u16> = halves.split(area).iter().map(|rect| rect.width).collect();
        assert_eq!(widths, [40, 41]);
        let centered = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(4),
            Constraint::Min(0),
        ]);
        let rows: Vec<(u16, u16)> = centered
            .split(area)
            .iter()
            .map(|rect| (rect.y, rect.height))
            .collect();
        assert_eq!(rows, [(0, 3), (3, 4), (7, 3)]);
        let tight = Layout::vertical([Constraint::Length(8), Constraint::Length(8)]);
        let heights: Vec<u16> = tight.split(area).iter().map(|rect| rect.height).collect();
        assert_eq!(heights, [8, 2]);
    }

    #[test]
    fn lines_wrap_at_spaces_and_within_long_words() {
        let line = Line::from(vec![
            Span::styled("Meanings: ", Style::default().add_modifier(Modifier::Bold)),
            Span::raw("foot, leg, sufficient"),
        ]);
        let rows: Vec<String> = wrap(&line, 12).iter().map(Line::to_string).collect();
        assert_eq!(rows, ["Meanings:", "foot, leg,", "sufficient"]);
        assert!(wrap(&line, 12)[0].spans.iter().all(|span| span.style.bold));
        let rows: Vec<String> = wrap(&Line::from("abcdefgh ij"), 3)
            .iter()
            .map(Line::to_string)
            .collect();
        assert_eq!(rows, ["abc", "def", "gh", "ij"]);
    }

    #[test]
    fn pictures_are_hidden_from_where_they_are_drawn_over() {
        let picture = Picture {
            text: "輪".to_string(),
            lines: 1,
            rows: 4,
            ink: Color::Indexed(231),
            background: Color::Indexed(161),
        };
        let mut frame = Frame::new(20, 10);
        let paragraph = Paragraph::new(vec![Line::default(); 6]).picture(picture.clone());
        frame.render_widget(
            paragraph.block(Block::default().borders(Borders::ALL)),
            Rect::new(0, 0, 20, 8),
        );
        frame.print(0, 9, "below", Style::default(), 20);
        frame.render_widget(Clear, Rect::new(5, 5, 4, 4));
        let pictures = frame.take_pictures();
        assert_eq!(pictures.len(), 1);
        assert_eq!(pictures[0].area, Rect::new(1, 1, 18, 4));
        assert_eq!(pictures[0].full, Rect::new(1, 1, 18, 6));

        let mut frame = Frame::new(20, 10);
        frame.place(Rect::new(0, 2, 20, 4), picture);
        frame.print(3, 1, "above", Style::default(), 20);
        frame.render_widget(Clear, Rect::new(0, 0, 20, 3));
        assert!(frame.take_pictures().is_empty());
    }

    #[test]
    fn frames_draw_borders_titles_and_wide_text() {
        let mut frame = Frame::new(12, 4);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title(" 足 ");
        let area = frame.area();
        frame.render_widget(Paragraph::new("あしたも晴れ").block(block), area);
        assert_eq!(
            Grid::draw(frame).text(),
            "╭ 足  ──────╮\n│あ し た も 晴 │\n│          │\n╰──────────╯\n"
        );
    }
}

//! The cards on the main menu.

use chrono::{DateTime, Days, Duration, NaiveDate, TimeZone, Utc};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};

use crate::SUBJECT_INK;
use crate::history::History;

/// Three lines and borders.
const MIN_HEIGHT: u16 = 5;
const MAX_TOP_HEIGHT: u16 = FORECAST_DAYS as u16 + 2;
const MAX_BOTTOM_HEIGHT: u16 = 9;

const FORECAST_DAYS: usize = 5;
const WEEK: u16 = 7;

// From the 256-color palette, as not all terminals support RGB colors.
const BAR_COLOR: Color = Color::Indexed(71); // #5faf5f
const EMPTY_COLOR: Color = Color::Indexed(238); // #444444
/// From blue to magenta.
const GAUGE_COLORS: [Color; 6] = [
    Color::Indexed(62),  // #5f5fd7
    Color::Indexed(98),  // #875fd7
    Color::Indexed(134), // #af5fd7
    Color::Indexed(170), // #d75fd7
    Color::Indexed(163), // #d700af
    Color::Indexed(164), // #d700d7
];

/// How many reviews become available, not counting those that already are.
pub struct Forecast {
    pub next_24_hours: usize,
    pub days: Vec<(NaiveDate, usize)>,
}

impl Forecast {
    /// Counts reviews by day in the time zone of `now`.
    pub fn new<Z: TimeZone>(upcoming: &[DateTime<Utc>], now: DateTime<Z>) -> Self {
        let zone = now.timezone();
        let today = now.date_naive();
        let mut days: Vec<_> = (0..FORECAST_DAYS as u64)
            .map(|offset| (today + Days::new(offset), 0))
            .collect();
        for time in upcoming {
            let date = time.with_timezone(&zone).date_naive();
            if let Some((_, count)) = days.iter_mut().find(|(day, _)| *day == date) {
                *count += 1;
            }
        }
        let end = now.with_timezone(&Utc) + Duration::hours(24);
        Self {
            next_24_hours: upcoming.iter().filter(|time| **time <= end).count(),
            days,
        }
    }
}

/// A subject that was answered wrong.
pub struct Mistake {
    pub name: String,
    pub color: Color,
}

/// What the cards show.
pub struct Dashboard<'a> {
    pub today: NaiveDate,
    /// How many reviews are available now.
    pub reviews: usize,
    pub forecast: Forecast,
    pub history: &'a History,
    /// From newest to oldest.
    pub mistakes: Vec<Mistake>,
}

impl Dashboard<'_> {
    /// Draws the cards in two rows, or only the first if there is no room for both.
    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let has_bottom = area.height >= 2 * MIN_HEIGHT;
        let top_height = if has_bottom {
            (area.height / 2).min(MAX_TOP_HEIGHT)
        } else {
            area.height.min(MAX_TOP_HEIGHT)
        };
        let bottom_height = if has_bottom {
            (area.height - top_height).min(MAX_BOTTOM_HEIGHT)
        } else {
            0
        };
        let [top, bottom, _] = Layout::vertical([
            Constraint::Length(top_height),
            Constraint::Length(bottom_height),
            Constraint::Min(0),
        ])
        .areas(area);

        let [forecast, streak] =
            Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(top);
        self.render_forecast(frame, forecast);
        self.render_streak(frame, streak);

        if has_bottom {
            let [mistakes, reviews, accuracy] = Layout::horizontal([
                Constraint::Percentage(40),
                Constraint::Percentage(30),
                Constraint::Percentage(30),
            ])
            .areas(bottom);
            self.render_mistakes(frame, mistakes);
            self.render_reviews(frame, reviews);
            self.render_accuracy(frame, accuracy);
        }
    }

    fn render_forecast(&self, frame: &mut Frame, area: Rect) {
        let title = format!(" Next 24 hours: +{} ", self.forecast.next_24_hours);
        let block = card().title(Line::styled(title, bold()));
        let inner = block.inner(area);
        let most = self.forecast.days.iter().map(|(_, count)| *count).max();
        let most = most.unwrap_or(0).max(1);
        // The label and the counts take the rest.
        let bar_width = usize::from(inner.width).saturating_sub(6 + 6 + 6);

        let mut total = self.reviews;
        let lines = self.forecast.days.iter().map(|(date, count)| {
            total += count;
            let filled = match count {
                0 => 0,
                count => (count * bar_width / most).clamp(1.min(bar_width), bar_width),
            };
            let added = match count {
                0 => String::new(),
                count => format!("+{count}"),
            };
            Line::from(vec![
                Span::raw(format!("{:>5} ", self.day_label(*date))),
                Span::styled(" ".repeat(filled), Style::default().bg(BAR_COLOR)),
                Span::raw(" ".repeat(bar_width - filled)),
                Span::styled(
                    format!("{added:>6}"),
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{total:>6}"), Style::default().fg(Color::Gray)),
            ])
        });
        let lines: Vec<_> = lines.collect();
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn render_streak(&self, frame: &mut Frame, area: Rect) {
        let block = card().title(Line::styled(" Study streak ", bold()));
        let inner = block.inner(area);
        let column = usize::from((inner.width / WEEK).min(7));

        let mut labels = Vec::new();
        let mut marks = Vec::new();
        for ago in (0..u64::from(WEEK)).rev() {
            let date = self.today - Days::new(ago);
            let is_studied = self.history.is_studied(date);
            let style = match (ago, is_studied) {
                (0, _) => Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
                _ => Style::default().fg(Color::Gray),
            };
            let label = self.day_label(date);
            // "Today" may use the whole column, but others must not run together.
            let fitting = if column < 5 {
                column.saturating_sub(1)
            } else {
                column
            };
            let label: String = label.chars().take(fitting).collect();
            labels.push(Span::styled(format!("{label:^column$}"), style));
            let (mark, color) = match is_studied {
                true => ("●", Color::Green),
                false => ("○", EMPTY_COLOR),
            };
            marks.push(Span::styled(
                format!("{mark:^column$}"),
                Style::default().fg(color),
            ));
        }
        let streak = Line::from(vec![
            Span::styled(format!("{} 日", self.history.streak(self.today)), bold()),
            Span::styled(
                format!("   Best: {} 日", self.history.best_streak()),
                Style::default().fg(Color::Gray),
            ),
        ]);
        let mut lines = vec![streak, Line::from(labels), Line::from(marks)];
        if inner.height > 3 {
            lines.insert(1, Line::default());
        }
        render_centered(frame, area, block, lines);
    }

    fn render_mistakes(&self, frame: &mut Frame, area: Rect) {
        let title = match self.mistakes.len() {
            0 => " Recent mistakes ".to_string(),
            count => format!(" Recent mistakes: {count} "),
        };
        let block = card().title(Line::styled(title, bold()));
        let inner = block.inner(area);
        if self.mistakes.is_empty() {
            let none = Line::styled("None in 24 hours", Style::default().fg(Color::Gray));
            render_centered(frame, area, block, vec![none]);
            return;
        }
        // Tiles have a blank row between them.
        let rows = usize::from(inner.height).div_ceil(2);
        let mut lines = Vec::new();
        for line in tiles(&self.mistakes, inner.width.into(), rows) {
            lines.push(line);
            lines.push(Line::default());
        }
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }

    fn render_reviews(&self, frame: &mut Frame, area: Rect) {
        let block = card().title(Line::styled(" Reviews today ", bold()));
        let yesterday = self.history.day(self.today - Days::new(1)).reviews;
        let lines = vec![
            Line::styled(
                self.history.day(self.today).reviews.to_string(),
                bold().fg(Color::Magenta),
            ),
            Line::default(),
            Line::styled(
                format!("Yesterday: {yesterday}"),
                Style::default().fg(Color::Gray),
            ),
        ];
        render_centered(frame, area, block, lines);
    }

    fn render_accuracy(&self, frame: &mut Frame, area: Rect) {
        let block = card().title(Line::styled(" Correct, 7 days ", bold()));
        let inner = block.inner(area);
        let accuracy = self.history.accuracy(self.today);
        let previous = self.history.accuracy(self.today - Days::new(7));
        let lines = vec![
            Line::styled(percentage(accuracy), bold()),
            gauge(
                accuracy.unwrap_or(0.0),
                inner.width.saturating_sub(2).into(),
            ),
            Line::styled(
                format!("Previous: {}", percentage(previous)),
                Style::default().fg(Color::Gray),
            ),
        ];
        render_centered(frame, area, block, lines);
    }

    fn day_label(&self, date: NaiveDate) -> String {
        if date == self.today {
            "Today".to_string()
        } else {
            date.format("%a").to_string()
        }
    }
}

fn card() -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
}

fn bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

/// Draws lines in the middle of a card.
fn render_centered(frame: &mut Frame, area: Rect, block: Block, mut lines: Vec<Line>) {
    let free = usize::from(block.inner(area).height).saturating_sub(lines.len());
    for _ in 0..free / 2 {
        lines.insert(0, Line::default());
    }
    let card = Paragraph::new(lines)
        .alignment(Alignment::Center)
        .block(block);
    frame.render_widget(card, area);
}

fn percentage(share: Option<f64>) -> String {
    match share {
        Some(share) => format!("{:.2}%", share * 100.0),
        None => "–".to_string(),
    }
}

/// A bar made of backgrounds, which leave no gaps between cells.
fn gauge(share: f64, width: usize) -> Line<'static> {
    let filled = (share * width as f64).round() as usize;
    let cells = (0..width).map(|index| {
        let color = if index < filled {
            GAUGE_COLORS[index * GAUGE_COLORS.len() / width]
        } else {
            EMPTY_COLOR
        };
        Span::styled(" ", Style::default().bg(color))
    });
    Line::from(cells.collect::<Vec<_>>())
}

/// Lays out mistakes in at most `rows` lines, ending with how many did not fit.
fn tiles(mistakes: &[Mistake], width: usize, rows: usize) -> Vec<Line<'static>> {
    let tile = |mistake: &Mistake| {
        let style = bold().fg(SUBJECT_INK).bg(mistake.color);
        Span::styled(format!(" {} ", mistake.name), style)
    };
    let mut lines: Vec<Vec<Span>> = vec![Vec::new()];
    let mut used = 0;
    for (index, mistake) in mistakes.iter().enumerate() {
        let tile = tile(mistake);
        let left = mistakes.len() - index - 1;
        // Leave room for the number on the last line, unless nothing comes after this.
        let reserved = match left {
            0 => 0,
            left => format!(" +{left}").len(),
        };
        let gap = |used: usize| usize::from(used > 0);
        let limit = |is_last: bool| width.saturating_sub(if is_last { reserved } else { 0 });
        if used > 0 && used + 1 + tile.width() > limit(lines.len() >= rows) {
            if lines.len() >= rows {
                let hidden =
                    Span::styled(format!(" +{}", left + 1), Style::default().fg(Color::Gray));
                lines.last_mut().expect("there is a line").push(hidden);
                break;
            }
            lines.push(Vec::new());
            used = 0;
        }
        let line = lines.last_mut().expect("there is a line");
        if gap(used) > 0 {
            line.push(Span::raw(" "));
        }
        used += gap(used) + tile.width();
        line.push(tile);
    }
    lines.into_iter().map(Line::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    #[test]
    fn forecasts_count_days_in_the_users_time_zone() {
        let now: DateTime<FixedOffset> = "2026-11-25T20:30:00+09:00".parse().unwrap();
        let upcoming = [
            "2026-11-25T14:00:00Z", // 23:00
            "2026-11-25T15:00:00Z", // midnight
            "2026-11-26T11:00:00Z",
            "2026-11-26T12:00:00Z", // more than 24 hours later
            "2026-12-20T00:00:00Z",
        ]
        .map(|time| time.parse().unwrap());
        let forecast = Forecast::new(&upcoming, now);
        assert_eq!(forecast.next_24_hours, 3);
        let counts: Vec<_> = forecast.days.iter().map(|(_, count)| *count).collect();
        assert_eq!(counts, [1, 3, 0, 0, 0]);
        assert_eq!(forecast.days[0].0, now.date_naive());
    }

    #[test]
    fn mistakes_that_do_not_fit_are_counted() {
        let mistakes: Vec<_> = ["作業", "親友", "集める", "研", "南東"]
            .map(|name| Mistake {
                name: name.to_string(),
                color: Color::Magenta,
            })
            .into();
        let lines = |width, rows| -> Vec<String> {
            let lines = tiles(&mistakes, width, rows);
            assert!(lines.iter().all(|line| line.width() <= width));
            lines.iter().map(Line::to_string).collect()
        };
        assert_eq!(lines(20, 1), [" 作業   親友  +3"]);
        assert_eq!(lines(20, 2), [" 作業   親友 ", " 集める   研   南東 "]);
        assert_eq!(lines(19, 2), [" 作業   親友 ", " 集める   研  +1"]);
        assert_eq!(lines(19, 3).len(), 3);
        assert_eq!(lines(80, 1).len(), 1);
        assert!(!lines(80, 1)[0].contains('+'));
    }

    #[test]
    fn gauges_fill_their_width() {
        for (share, filled) in [(0.0, 0), (0.5, 5), (1.0, 10)] {
            let gauge = gauge(share, 10);
            let is_filled = |span: &&Span| span.style.bg != Some(EMPTY_COLOR);
            assert_eq!(gauge.width(), 10);
            assert_eq!(gauge.spans.iter().filter(is_filled).count(), filled);
        }
    }
}

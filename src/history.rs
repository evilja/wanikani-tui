//! What was studied on which day. WaniKani's API does not report past reviews, only when each
//! subject was last reviewed and lessons were done, so what this app records adds to that.

use std::collections::BTreeMap;

use chrono::{DateTime, Days, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

/// How long mistakes are kept.
const RECENT: Duration = Duration::hours(24);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct History {
    /// By date in the user's time zone.
    days: BTreeMap<NaiveDate, Day>,
    /// From oldest to newest, with each subject at most once.
    mistakes: Vec<Mistake>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Day {
    pub reviews: usize,
    /// Reviews without a wrong answer.
    pub correct: usize,
    pub lessons: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Mistake {
    subject_id: u64,
    at: DateTime<Utc>,
}

impl History {
    pub fn add_review(
        &mut self,
        subject_id: u64,
        is_correct: bool,
        at: DateTime<Utc>,
        date: NaiveDate,
    ) {
        let day = self.days.entry(date).or_default();
        day.reviews += 1;
        day.correct += usize::from(is_correct);
        self.mistakes.retain(|mistake| at - mistake.at < RECENT);
        if !is_correct {
            self.mistakes
                .retain(|mistake| mistake.subject_id != subject_id);
            self.mistakes.push(Mistake { subject_id, at });
        }
    }

    pub fn add_lesson(&mut self, date: NaiveDate) {
        self.days.entry(date).or_default().lessons += 1;
    }

    /// Marks a day as studied without knowing how much.
    pub fn add_activity(&mut self, date: NaiveDate) {
        self.days.entry(date).or_default();
    }

    /// Combines two records that may describe the same reviews and lessons, such as those of this
    /// app and those from WaniKani, so they are not counted twice.
    pub fn merged(&self, other: &History) -> History {
        let mut days = self.days.clone();
        for (date, theirs) in &other.days {
            let day = days.entry(*date).or_default();
            if theirs.reviews > day.reviews {
                day.reviews = theirs.reviews;
                day.correct = theirs.correct;
            }
            day.lessons = day.lessons.max(theirs.lessons);
        }
        let mut mistakes: Vec<_> = self
            .mistakes
            .iter()
            .chain(&other.mistakes)
            .cloned()
            .collect();
        mistakes.sort_by_key(|mistake| mistake.at);
        // Keep each subject's newest mistake.
        let mut seen = std::collections::HashSet::new();
        mistakes.reverse();
        mistakes.retain(|mistake| seen.insert(mistake.subject_id));
        mistakes.reverse();
        History { days, mistakes }
    }

    pub fn day(&self, date: NaiveDate) -> Day {
        self.days.get(&date).copied().unwrap_or_default()
    }

    pub fn is_studied(&self, date: NaiveDate) -> bool {
        self.days.contains_key(&date)
    }

    /// How many days in a row were studied. Today still counts as open until it is over.
    pub fn streak(&self, today: NaiveDate) -> usize {
        let last = if self.is_studied(today) {
            today
        } else {
            today - Days::new(1)
        };
        let days = (0..).map_while(|ago| last.checked_sub_days(Days::new(ago)));
        days.take_while(|date| self.is_studied(*date)).count()
    }

    pub fn best_streak(&self) -> usize {
        let mut best = 0;
        let mut current = 0;
        let mut previous = None;
        for date in self.days.keys() {
            let follows = previous.is_some() && previous == date.pred_opt();
            current = if follows { current + 1 } else { 1 };
            best = best.max(current);
            previous = Some(*date);
        }
        best
    }

    /// The share of reviews without a wrong answer in the seven days up to `last`, if there were
    /// any reviews.
    pub fn accuracy(&self, last: NaiveDate) -> Option<f64> {
        let first = last - Days::new(6);
        let (reviews, correct) = self
            .days
            .range(first..=last)
            .fold((0, 0), |(reviews, correct), (_, day)| {
                (reviews + day.reviews, correct + day.correct)
            });
        (reviews > 0).then(|| correct as f64 / reviews as f64)
    }

    /// Subjects that were recently answered wrong, starting with the latest.
    pub fn mistakes(&self, now: DateTime<Utc>) -> Vec<u64> {
        let recent = self.mistakes.iter().rev();
        recent
            .filter(|mistake| now - mistake.at < RECENT)
            .map(|mistake| mistake.subject_id)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    fn time(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    #[test]
    fn streaks_last_until_a_day_is_missed() {
        let mut history = History::default();
        assert_eq!(history.streak(date("2026-03-01")), 0);
        assert_eq!(history.best_streak(), 0);
        for day in ["2026-02-20", "2026-02-21", "2026-02-22", "2026-02-27"] {
            history.add_lesson(date(day));
        }
        history.add_review(1, true, time("2026-02-28T10:00:00Z"), date("2026-02-28"));
        assert_eq!(history.streak(date("2026-02-28")), 2);
        assert_eq!(history.streak(date("2026-03-01")), 2);
        assert_eq!(history.streak(date("2026-03-02")), 0);
        assert_eq!(history.best_streak(), 3);
    }

    #[test]
    fn accuracy_covers_seven_days() {
        let mut history = History::default();
        let mut add = |day: &str, is_correct| {
            let at = time(&format!("{day}T10:00:00Z"));
            history.add_review(1, is_correct, at, date(day));
        };
        add("2026-03-01", false);
        add("2026-03-02", true);
        add("2026-03-08", false);
        assert_eq!(history.accuracy(date("2026-03-08")), Some(0.5));
        assert_eq!(history.accuracy(date("2026-03-01")), Some(0.0));
        assert_eq!(history.accuracy(date("2026-02-28")), None);
        let day = history.day(date("2026-03-02"));
        assert_eq!((day.reviews, day.correct), (1, 1));
    }

    #[test]
    fn merging_does_not_count_twice() {
        let mut app = History::default();
        app.add_review(1, false, time("2026-03-01T10:00:00Z"), date("2026-03-01"));
        app.add_review(1, true, time("2026-03-01T14:00:00Z"), date("2026-03-01"));
        app.add_lesson(date("2026-03-01"));
        let mut wanikani = History::default();
        wanikani.add_review(1, true, time("2026-03-01T14:00:00Z"), date("2026-03-01"));
        wanikani.add_review(2, false, time("2026-03-01T12:00:00Z"), date("2026-03-01"));
        wanikani.add_review(3, true, time("2026-03-01T13:00:00Z"), date("2026-03-01"));
        wanikani.add_activity(date("2026-02-28"));

        let merged = app.merged(&wanikani);
        let day = merged.day(date("2026-03-01"));
        assert_eq!((day.reviews, day.correct, day.lessons), (3, 2, 1));
        assert!(merged.is_studied(date("2026-02-28")));
        assert_eq!(merged.streak(date("2026-03-01")), 2);
        assert_eq!(merged.mistakes(time("2026-03-01T15:00:00Z")), [2, 1]);
    }

    #[test]
    fn mistakes_are_forgotten_after_a_day() {
        let mut history = History::default();
        let mut add = |id, is_correct, at: &str| {
            history.add_review(id, is_correct, time(at), date("2026-03-01"));
        };
        add(1, false, "2026-03-01T10:00:00Z");
        add(2, false, "2026-03-01T11:00:00Z");
        add(3, true, "2026-03-01T12:00:00Z");
        add(1, false, "2026-03-01T13:00:00Z");
        assert_eq!(history.mistakes(time("2026-03-01T14:00:00Z")), [1, 2]);
        assert_eq!(history.mistakes(time("2026-03-02T11:00:00Z")), [1]);
        assert!(history.mistakes(time("2026-03-02T13:00:00Z")).is_empty());
    }
}

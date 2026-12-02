//! Learning progress, kept locally so that the app works without a connection.
//!
//! What WaniKani last said is kept apart from the changes it has not got yet. The current state is
//! the former with the latter applied to it, so nothing has to be undone if WaniKani disagrees.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use chrono::{DateTime, Duration, DurationRound, Local, Utc};
use serde::{Deserialize, Serialize};

use crate::SrsChange;
use crate::database::Database;
use crate::history::History;

const VERSION: u32 = 1;

const STARTING_STAGE: u64 = 1;
const PASSING_STAGE: u64 = 5;
const BURNING_STAGE: u64 = 9;
/// The SRS used by levels 3 and up, as hours until the next review for each stage.
const DEFAULT_HOURS: [i64; 9] = [0, 4, 8, 23, 47, 167, 335, 719, 2879];
/// The highest level that is available without a subscription.
const FREE_LEVEL: u64 = 3;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub subscription: Option<Subscription>,
    #[serde(default)]
    pub current_vacation_started_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Subscription {
    #[serde(default)]
    max_level_granted: Option<u64>,
    #[serde(default)]
    period_ends_at: Option<DateTime<Utc>>,
}

impl Account {
    fn max_level(&self, now: DateTime<Utc>) -> u64 {
        let Some(subscription) = &self.subscription else {
            return u64::MAX;
        };
        let max_level = subscription.max_level_granted.unwrap_or(u64::MAX);
        match subscription.period_ends_at {
            Some(end) if end <= now => max_level.min(FREE_LEVEL),
            _ => max_level,
        }
    }
}

/// How an API resource of an assignment is laid out.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Assignment {
    pub id: u64,
    #[serde(default)]
    data_updated_at: Option<DateTime<Utc>>,
    pub data: AssignmentData,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssignmentData {
    pub subject_id: u64,
    #[serde(default)]
    pub srs_stage: u64,
    #[serde(default)]
    pub unlocked_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub available_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub passed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub burned_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub hidden: bool,
}

/// How an API resource of a review statistic is laid out. It changes when its subject is reviewed.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewStatistic {
    #[serde(default)]
    data_updated_at: Option<DateTime<Utc>>,
    data: ReviewStatisticData,
}

/// How an API resource of a study material is laid out. It holds the user's own meanings.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StudyMaterial {
    pub id: u64,
    #[serde(default)]
    data_updated_at: Option<DateTime<Utc>>,
    pub data: StudyMaterialData,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StudyMaterialData {
    pub subject_id: u64,
    #[serde(default)]
    pub meaning_synonyms: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ReviewStatisticData {
    subject_id: u64,
    #[serde(default)]
    meaning_correct: u64,
    #[serde(default)]
    meaning_incorrect: u64,
    #[serde(default)]
    meaning_current_streak: u64,
    #[serde(default)]
    reading_incorrect: u64,
    #[serde(default)]
    reading_current_streak: u64,
}

impl ReviewStatistic {
    /// When the subject was last reviewed, and whether that review had a wrong answer.
    fn last_review(&self) -> Option<(DateTime<Utc>, bool)> {
        let data = &self.data;
        if data.meaning_correct + data.meaning_incorrect == 0 {
            return None;
        }
        // A review ends with a right answer, so a streak of one follows a wrong answer in it.
        let was_wrong = |incorrect, streak| incorrect > 0 && streak == 1;
        let is_wrong = was_wrong(data.meaning_incorrect, data.meaning_current_streak)
            || was_wrong(data.reading_incorrect, data.reading_current_streak);
        Some((self.data_updated_at?, is_wrong))
    }
}

/// How an API resource of a spaced repetition system is laid out.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SrsSystem {
    id: u64,
    data: SrsSystemData,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SrsSystemData {
    starting_stage_position: u64,
    passing_stage_position: u64,
    burning_stage_position: u64,
    stages: Vec<SrsStage>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SrsStage {
    position: u64,
    interval: Option<i64>,
    interval_unit: Option<String>,
}

impl SrsStage {
    fn interval(&self) -> Option<Duration> {
        let interval = self.interval?;
        match self.interval_unit.as_deref()? {
            "milliseconds" => Duration::try_milliseconds(interval),
            "seconds" => Duration::try_seconds(interval),
            "minutes" => Duration::try_minutes(interval),
            "hours" => Duration::try_hours(interval),
            "days" => Duration::try_days(interval),
            "weeks" => Duration::try_weeks(interval),
            _ => None,
        }
    }
}

impl Default for SrsSystem {
    fn default() -> Self {
        let stage = |(position, hours): (usize, &i64)| SrsStage {
            position: position as u64,
            interval: (*hours > 0).then_some(*hours),
            interval_unit: Some("hours".to_string()),
        };
        Self {
            id: 1,
            data: SrsSystemData {
                starting_stage_position: STARTING_STAGE,
                passing_stage_position: PASSING_STAGE,
                burning_stage_position: BURNING_STAGE,
                stages: DEFAULT_HOURS.iter().enumerate().map(stage).collect(),
            },
        }
    }
}

impl SrsSystem {
    fn stage_after_review(&self, stage: u64, incorrect_answers: u64) -> u64 {
        let system = &self.data;
        if incorrect_answers == 0 {
            return (stage + 1).min(system.burning_stage_position);
        }
        let is_passed = stage >= system.passing_stage_position;
        let penalty = incorrect_answers.div_ceil(2) * if is_passed { 2 } else { 1 };
        stage
            .saturating_sub(penalty)
            .max(system.starting_stage_position)
    }

    /// When an item that reached `stage` is reviewed next. WaniKani counts from the start of the
    /// hour.
    fn next_review(&self, stage: u64, at: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let stages = &self.data.stages;
        let interval = stages.iter().find(|s| s.position == stage)?.interval()?;
        Some(at.duration_trunc(Duration::hours(1)).unwrap_or(at) + interval)
    }
}

/// Something the user did that WaniKani has not got yet.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    /// Identifies the change, in the order they were made.
    pub id: u64,
    pub subject_id: u64,
    /// The subject's name, for messages.
    pub name: String,
    pub at: DateTime<Utc>,
    system_id: Option<u64>,
    /// Whether an earlier change to the same subject was still unsent.
    follows_another: bool,
    /// WaniKani does not accept the change before this.
    pub hold_until: Option<DateTime<Utc>>,
    pub kind: ChangeKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ChangeKind {
    Review {
        incorrect_meaning_answers: u32,
        incorrect_reading_answers: u32,
    },
    StartLesson,
    AddSynonym(String),
}

/// Replaces the file at `path` in one step, so that it is never left half written.
pub fn write(path: &Path, json: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("tmp");
    let mut file = File::create(&temporary)?;
    file.write_all(json)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

#[derive(Default, Serialize, Deserialize)]
pub struct Progress {
    version: u32,
    pub account: Option<Account>,
    /// As WaniKani last reported them, by subject.
    assignments: HashMap<u64, Assignment>,
    /// When the newest assignment was updated, as reported by WaniKani.
    pub updated_at: Option<String>,
    #[serde(default)]
    systems: Vec<SrsSystem>,
    changes: VecDeque<Change>,
    next_id: u64,
    /// What was studied in this app.
    #[serde(default)]
    pub history: History,
    /// As WaniKani last reported them, by subject.
    #[serde(default)]
    statistics: HashMap<u64, ReviewStatistic>,
    /// When the newest review statistic was updated, as reported by WaniKani.
    #[serde(default)]
    pub statistics_updated_at: Option<String>,
    /// Whether review statistics were ever downloaded. Assignments from before then lack the
    /// dates that the history uses.
    #[serde(default)]
    has_statistics: bool,
    /// The user's synonyms, as WaniKani last reported them, by subject.
    #[serde(default)]
    study_materials: HashMap<u64, StudyMaterial>,
    /// When the newest study material was updated, as reported by WaniKani.
    #[serde(default)]
    pub study_materials_updated_at: Option<String>,
    /// The current state of assignments that have changes, by subject.
    #[serde(skip)]
    predicted: HashMap<u64, Assignment>,
    /// What WaniKani's reports say was studied.
    #[serde(skip)]
    reported_history: History,
}

/// What to do with a change that WaniKani did not accept.
#[derive(Debug, PartialEq)]
pub enum Rejection {
    /// It will be sent again when WaniKani accepts it.
    Held,
    /// WaniKani already has an equivalent change.
    AlreadyDone,
    Lost,
}

impl Progress {
    /// Loads the progress at `path`. A file that cannot be understood is moved out of the way and
    /// described in the second value, as it may have changes that were not sent.
    pub fn load(path: &Path) -> io::Result<(Self, Option<String>)> {
        let json = match fs::read(path) {
            Ok(json) => json,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok((Self::default(), None));
            }
            Err(error) => return Err(error),
        };
        let progress = serde_json::from_slice::<Self>(&json)
            .ok()
            .filter(|progress| progress.version == VERSION);
        if let Some(mut progress) = progress {
            progress.predict();
            progress.update_reported_history();
            return Ok((progress, None));
        }
        let broken = path.with_extension("broken");
        fs::rename(path, &broken)?;
        let message = format!(
            "Could not read the stored progress: see {}.",
            broken.display()
        );
        Ok((Self::default(), Some(message)))
    }

    pub fn json(&mut self) -> Vec<u8> {
        self.version = VERSION;
        serde_json::to_vec(self).expect("progress can always be written as JSON")
    }

    /// Whether progress was ever downloaded.
    pub fn is_synced(&self) -> bool {
        self.updated_at.is_some()
    }

    pub fn set_systems(&mut self, systems: Vec<SrsSystem>) {
        if !systems.is_empty() {
            self.systems = systems;
        }
    }

    /// Takes over what WaniKani reported, unless something newer is known already.
    pub fn merge(&mut self, assignments: Vec<Assignment>, updated_at: Option<String>) {
        for assignment in assignments {
            self.merge_one(assignment);
        }
        self.updated_at = updated_at.or(self.updated_at.take());
        self.predict();
        self.update_reported_history();
    }

    /// When the newest assignment that is known in full was updated.
    pub fn assignments_updated_at(&self) -> Option<String> {
        self.updated_at.clone().filter(|_| self.has_statistics)
    }

    /// Takes over the review statistics that WaniKani reported.
    pub fn merge_statistics(
        &mut self,
        statistics: Vec<ReviewStatistic>,
        updated_at: Option<String>,
    ) {
        for statistic in statistics {
            let subject_id = statistic.data.subject_id;
            let known = self.statistics.get(&subject_id);
            if known.is_none_or(|known| known.data_updated_at <= statistic.data_updated_at) {
                self.statistics.insert(subject_id, statistic);
            }
        }
        self.statistics_updated_at = updated_at.or(self.statistics_updated_at.take());
        self.has_statistics = true;
        self.update_reported_history();
    }

    /// Takes over the study materials that WaniKani reported.
    pub fn merge_study_materials(
        &mut self,
        materials: Vec<StudyMaterial>,
        updated_at: Option<String>,
    ) {
        for material in materials {
            let subject_id = material.data.subject_id;
            let known = self.study_materials.get(&subject_id);
            if known.is_none_or(|known| known.data_updated_at <= material.data_updated_at) {
                self.study_materials.insert(subject_id, material);
            }
        }
        self.study_materials_updated_at = updated_at.or(self.study_materials_updated_at.take());
    }

    /// The meanings the user added to a subject, including those not sent yet.
    pub fn meaning_synonyms(&self, subject_id: u64) -> Vec<String> {
        let known = self.study_materials.get(&subject_id);
        let added = self.changes.iter().filter_map(|change| match &change.kind {
            ChangeKind::AddSynonym(synonym) if change.subject_id == subject_id => Some(synonym),
            _ => None,
        });
        known
            .into_iter()
            .flat_map(|material| &material.data.meaning_synonyms)
            .chain(added)
            .cloned()
            .collect()
    }

    /// What was studied, both in this app and as WaniKani reports it.
    pub fn study_history(&self) -> History {
        self.history.merged(&self.reported_history)
    }

    fn update_reported_history(&mut self) {
        let date = |time: DateTime<Utc>| time.with_timezone(&Local).date_naive();
        let mut history = History::default();
        for assignment in self.assignments.values() {
            let data = &assignment.data;
            if let Some(started_at) = data.started_at {
                history.add_lesson(date(started_at));
            }
            // These are reviews too, but they may be the last one, which is counted below.
            for time in [data.passed_at, data.burned_at].into_iter().flatten() {
                history.add_activity(date(time));
            }
        }
        let mut reviews: Vec<_> = self
            .statistics
            .values()
            .filter_map(|statistic| Some((statistic.data.subject_id, statistic.last_review()?)))
            .collect();
        reviews.sort_by_key(|(_, (at, _))| *at);
        for (subject_id, (at, is_wrong)) in reviews {
            history.add_review(subject_id, !is_wrong, at, date(at));
        }
        self.reported_history = history;
    }

    fn merge_one(&mut self, assignment: Assignment) {
        let subject_id = assignment.data.subject_id;
        let known = self.assignments.get(&subject_id);
        if known.is_none_or(|known| known.data_updated_at <= assignment.data_updated_at) {
            self.assignments.insert(subject_id, assignment);
        }
    }

    pub fn assignment_id(&self, subject_id: u64) -> Option<u64> {
        Some(self.assignments.get(&subject_id)?.id)
    }

    /// The current state of all assignments.
    fn current(&self) -> impl Iterator<Item = &AssignmentData> {
        self.assignments.iter().map(|(subject_id, assignment)| {
            let current = self.predicted.get(subject_id).unwrap_or(assignment);
            &current.data
        })
    }

    /// Whether a subject can be studied with the user's subscription, and they are not on vacation.
    fn is_accessible(&self, subject_id: u64, database: &Database, now: DateTime<Utc>) -> bool {
        let Some(account) = &self.account else {
            return true;
        };
        let level = database.subject(subject_id).map(|s| s.data.level);
        account.current_vacation_started_at.is_none()
            && level.is_none_or(|level| level <= account.max_level(now))
    }

    /// When items that were learned are reviewed next, and their subjects.
    fn scheduled(
        &self,
        database: &Database,
        now: DateTime<Utc>,
    ) -> impl Iterator<Item = (DateTime<Utc>, u64)> {
        self.current()
            .filter(|item| !item.hidden && item.started_at.is_some())
            .filter(|item| (STARTING_STAGE..BURNING_STAGE).contains(&item.srs_stage))
            .filter_map(|item| Some((item.available_at?, item.subject_id)))
            .filter(move |(_, id)| self.is_accessible(*id, database, now))
    }

    /// The subjects to review, starting with those that have waited longest.
    pub fn reviews(&self, database: &Database, now: DateTime<Utc>) -> Vec<u64> {
        let mut due: Vec<_> = self
            .scheduled(database, now)
            .filter(|(available_at, _)| *available_at <= now)
            .collect();
        due.sort();
        due.into_iter().map(|(_, id)| id).collect()
    }

    /// When further reviews become available.
    pub fn upcoming_reviews(&self, database: &Database, now: DateTime<Utc>) -> Vec<DateTime<Utc>> {
        self.scheduled(database, now)
            .map(|(available_at, _)| available_at)
            .filter(|available_at| *available_at > now)
            .collect()
    }

    /// The subjects to learn, in WaniKani's order.
    pub fn lessons(&self, database: &Database, now: DateTime<Utc>) -> Vec<u64> {
        let mut ids: Vec<_> = self
            .current()
            .filter(|item| !item.hidden && item.started_at.is_none())
            .filter(|item| item.unlocked_at.is_some_and(|unlocked| unlocked <= now))
            .map(|item| item.subject_id)
            .filter(|id| self.is_accessible(*id, database, now))
            .collect();
        ids.sort_by_key(|id| {
            let order = database
                .subject(*id)
                .map(|subject| (subject.data.level, subject.data.lesson_position));
            (order.unwrap_or((u64::MAX, u64::MAX)), *id)
        });
        ids
    }

    /// The subjects that were learned after `since`, starting with the latest.
    pub fn recent_lessons(
        &self,
        database: &Database,
        since: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Vec<u64> {
        let mut learned: Vec<_> = self
            .current()
            .filter(|item| !item.hidden)
            .filter_map(|item| Some((item.started_at?, item.subject_id)))
            .filter(|(started_at, _)| *started_at > since)
            .filter(|(_, id)| self.is_accessible(*id, database, now))
            .collect();
        learned.sort_by(|left, right| right.cmp(left));
        learned.into_iter().map(|(_, id)| id).collect()
    }

    /// The subjects that were burned.
    pub fn burned(&self, database: &Database, now: DateTime<Utc>) -> Vec<u64> {
        let mut ids: Vec<_> = self
            .current()
            .filter(|item| !item.hidden && item.srs_stage >= BURNING_STAGE)
            .map(|item| item.subject_id)
            .filter(|id| self.is_accessible(*id, database, now))
            .collect();
        ids.sort();
        ids
    }

    pub fn changes(&self) -> &VecDeque<Change> {
        &self.changes
    }

    pub fn change(&self, id: u64) -> Option<&Change> {
        self.changes.iter().find(|change| change.id == id)
    }

    /// Adds a change to send, and returns how it affects the item's SRS stage.
    pub fn add(
        &mut self,
        subject_id: u64,
        name: String,
        system_id: Option<u64>,
        kind: ChangeKind,
        at: DateTime<Utc>,
    ) -> Option<SrsChange> {
        let follows_another = self.changes.iter().any(|c| c.subject_id == subject_id);
        let change = Change {
            id: self.next_id,
            subject_id,
            name,
            at,
            system_id,
            follows_another,
            hold_until: None,
            kind,
        };
        self.next_id += 1;
        self.record(&change);
        let srs_change = self.apply(&change);
        self.changes.push_back(change);
        srs_change
    }

    fn record(&mut self, change: &Change) {
        let date = change.at.with_timezone(&Local).date_naive();
        match change.kind {
            ChangeKind::Review {
                incorrect_meaning_answers,
                incorrect_reading_answers,
            } => {
                let is_correct = incorrect_meaning_answers + incorrect_reading_answers == 0;
                self.history
                    .add_review(change.subject_id, is_correct, change.at, date);
            }
            ChangeKind::StartLesson => self.history.add_lesson(date),
            ChangeKind::AddSynonym(_) => {}
        }
    }

    /// The next change to send. Changes to a subject are sent in order.
    pub fn next_change(&self, now: DateTime<Utc>) -> Option<&Change> {
        self.changes.iter().enumerate().find_map(|(index, change)| {
            let mut earlier = self.changes.iter().take(index);
            let is_ready = change.hold_until.is_none_or(|time| time <= now)
                && earlier.all(|earlier| earlier.subject_id != change.subject_id);
            is_ready.then_some(change)
        })
    }

    /// Handles a change that WaniKani accepted, given the resulting assignment if it is known.
    pub fn finish(&mut self, id: u64, assignment: Option<Assignment>) {
        if let (None, Some(change)) = (&assignment, self.change(id).cloned()) {
            // Changes to a subject are sent in order, so this is the first one.
            self.predicted.remove(&change.subject_id);
            self.apply(&change);
            if let Some(predicted) = self.predicted.remove(&change.subject_id) {
                self.assignments.insert(change.subject_id, predicted);
            }
        }
        // Keeps a sent synonym until WaniKani reports it.
        if let Some(Change {
            subject_id,
            kind: ChangeKind::AddSynonym(synonym),
            ..
        }) = self.change(id).cloned()
        {
            let material = self.study_materials.entry(subject_id).or_default();
            material.data.subject_id = subject_id;
            material.data.meaning_synonyms.push(synonym);
        }
        self.remove(id, assignment);
    }

    fn remove(&mut self, id: u64, assignment: Option<Assignment>) {
        self.changes.retain(|change| change.id != id);
        if let Some(assignment) = assignment {
            self.merge_one(assignment);
        }
        self.predict();
    }

    /// Handles a change that WaniKani did not accept, given the assignment's actual state.
    pub fn reject(&mut self, id: u64, assignment: Option<Assignment>) -> Rejection {
        let Some(change) = self.changes.iter_mut().find(|change| change.id == id) else {
            return Rejection::AlreadyDone;
        };
        let state = assignment.as_ref().map(|assignment| &assignment.data);
        let is_first_try = change.hold_until.is_none();
        let rejection = match (&change.kind, state) {
            (ChangeKind::Review { .. }, Some(state)) => match state.available_at {
                Some(available_at) if available_at > change.at => {
                    // Either WaniKani scheduled this review later than it was done here, or it was
                    // done elsewhere.
                    if is_first_try && change.follows_another {
                        change.hold_until = Some(available_at);
                        Rejection::Held
                    } else {
                        Rejection::AlreadyDone
                    }
                }
                // It is due, so try without the time it was done at.
                Some(_) if is_first_try => {
                    change.hold_until = Some(change.at);
                    Rejection::Held
                }
                Some(_) => Rejection::Lost,
                None => Rejection::AlreadyDone,
            },
            (ChangeKind::StartLesson, Some(state)) if state.started_at.is_some() => {
                Rejection::AlreadyDone
            }
            (ChangeKind::StartLesson, Some(_)) if is_first_try => {
                change.hold_until = Some(change.at);
                Rejection::Held
            }
            _ => Rejection::Lost,
        };
        if rejection == Rejection::Held {
            if let Some(assignment) = assignment {
                self.merge_one(assignment);
            }
            self.predict();
        } else {
            self.remove(id, assignment);
        }
        rejection
    }

    fn predict(&mut self) {
        self.predicted.clear();
        let changes = std::mem::take(&mut self.changes);
        for change in &changes {
            self.apply(change);
        }
        self.changes = changes;
    }

    /// Predicts what a change does to its assignment.
    fn apply(&mut self, change: &Change) -> Option<SrsChange> {
        let id = change.subject_id;
        let mut assignment = match self.predicted.get(&id) {
            Some(assignment) => assignment.clone(),
            None => self.assignments.get(&id)?.clone(),
        };
        let default = SrsSystem::default();
        let system = self
            .systems
            .iter()
            .find(|system| Some(system.id) == change.system_id)
            .unwrap_or(&default);

        // A change that is held counts from when WaniKani accepts it.
        let at = change
            .hold_until
            .map_or(change.at, |hold| hold.max(change.at));
        let item = &mut assignment.data;
        let from = item.srs_stage;
        item.srs_stage = match &change.kind {
            ChangeKind::Review {
                incorrect_meaning_answers,
                incorrect_reading_answers,
            } => {
                let incorrect = incorrect_meaning_answers + incorrect_reading_answers;
                system.stage_after_review(from, incorrect.into())
            }
            ChangeKind::StartLesson => {
                item.started_at = Some(at);
                system.data.starting_stage_position
            }
            ChangeKind::AddSynonym(_) => return None,
        };
        item.available_at = system.next_review(item.srs_stage, at);
        let to = item.srs_stage;
        self.predicted.insert(id, assignment);
        Some(SrsChange { from, to })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    fn assignment(subject_id: u64, stage: u64, available_at: &str, updated: &str) -> Assignment {
        Assignment {
            id: subject_id + 100,
            data_updated_at: Some(time(updated)),
            data: AssignmentData {
                subject_id,
                srs_stage: stage,
                unlocked_at: Some(time("2026-01-01T00:00:00Z")),
                started_at: (stage > 0).then(|| time("2026-01-01T00:00:00Z")),
                available_at: (stage > 0).then(|| time(available_at)),
                passed_at: None,
                burned_at: None,
                hidden: false,
            },
        }
    }

    const DUE: &str = "2026-03-01T10:00:00Z";
    const NOW: &str = "2026-03-01T10:40:00Z";

    fn progress(stage: u64) -> Progress {
        let mut progress = Progress::default();
        progress.merge(vec![assignment(1, stage, DUE, DUE)], Some(DUE.to_string()));
        progress
    }

    fn review(progress: &mut Progress, wrong: u32, at: &str) -> Option<SrsChange> {
        let kind = ChangeKind::Review {
            incorrect_meaning_answers: wrong,
            incorrect_reading_answers: 0,
        };
        progress.add(1, "輪".to_string(), Some(1), kind, time(at))
    }

    fn reviews(progress: &Progress, now: &str) -> Vec<u64> {
        progress.reviews(&Database::default(), time(now))
    }

    #[test]
    fn stages_follow_wanikanis_rules() {
        let system = SrsSystem::default();
        let cases = [
            (1, 0, 2),
            (4, 0, 5),
            (8, 0, 9),
            (4, 1, 3),
            (4, 2, 3),
            (4, 3, 2),
            (1, 5, 1),
            (5, 1, 3),
            (8, 3, 4),
            (5, 9, 1),
        ];
        for (stage, wrong, expected) in cases {
            assert_eq!(system.stage_after_review(stage, wrong), expected);
        }
        let next = |stage| system.next_review(stage, time("2026-03-01T10:40:00Z"));
        assert_eq!(next(1), Some(time("2026-03-01T14:00:00Z")));
        assert_eq!(next(3), Some(time("2026-03-02T09:00:00Z")));
        assert_eq!(next(9), None);
    }

    #[test]
    fn the_srs_of_wanikani_is_used_if_known() {
        let mut progress = progress(1);
        let json = r#"[{"id":2,"data":{"unlocking_stage_position":0,"starting_stage_position":1,
            "passing_stage_position":5,"burning_stage_position":9,"stages":[
            {"position":0,"interval":null,"interval_unit":null},
            {"position":2,"interval":14400,"interval_unit":"seconds"}]}}]"#;
        progress.set_systems(serde_json::from_str(json).unwrap());
        let kind = ChangeKind::Review {
            incorrect_meaning_answers: 0,
            incorrect_reading_answers: 0,
        };
        progress.add(1, String::new(), Some(2), kind, time(NOW));
        assert!(reviews(&progress, "2026-03-01T13:59:00Z").is_empty());
        assert_eq!(reviews(&progress, "2026-03-01T14:00:00Z"), [1]);
    }

    #[test]
    fn reviews_come_back_without_a_connection() {
        let mut progress = progress(1);
        assert!(reviews(&progress, "2026-03-01T09:59:00Z").is_empty());
        assert_eq!(reviews(&progress, NOW), [1]);
        let change = review(&mut progress, 0, NOW);
        assert_eq!(change, Some(SrsChange { from: 1, to: 2 }));
        assert!(reviews(&progress, "2026-03-01T17:59:00Z").is_empty());
        assert_eq!(reviews(&progress, "2026-03-01T18:00:00Z"), [1]);
        let change = review(&mut progress, 1, "2026-03-01T18:30:00Z");
        assert_eq!(change, Some(SrsChange { from: 2, to: 1 }));
        assert_eq!(progress.changes().len(), 2);
    }

    #[test]
    fn lessons_become_reviews_without_a_connection() {
        let mut progress = progress(0);
        let lessons = |progress: &Progress| progress.lessons(&Database::default(), time(NOW));
        assert_eq!(lessons(&progress), [1]);
        progress.add(1, String::new(), None, ChangeKind::StartLesson, time(NOW));
        assert!(lessons(&progress).is_empty());
        assert_eq!(reviews(&progress, "2026-03-01T14:00:00Z"), [1]);
    }

    #[test]
    fn extra_study_finds_recent_lessons_and_burned_items() {
        let mut progress = Progress::default();
        let mut burned = assignment(2, 9, DUE, DUE);
        burned.data.available_at = None;
        let mut hidden = assignment(3, 9, DUE, DUE);
        hidden.data.hidden = true;
        progress.merge(
            vec![
                assignment(1, 0, DUE, DUE),
                burned,
                hidden,
                assignment(4, 1, DUE, DUE),
            ],
            None,
        );
        let database = Database::default();
        let recent = |progress: &Progress| {
            progress.recent_lessons(&database, time("2026-02-28T10:40:00Z"), time(NOW))
        };
        assert!(recent(&progress).is_empty());
        progress.add(1, String::new(), None, ChangeKind::StartLesson, time(NOW));
        assert_eq!(recent(&progress), [1]);
        let since_new_year =
            progress.recent_lessons(&database, time("2025-12-31T00:00:00Z"), time(NOW));
        assert_eq!(since_new_year, [1, 4, 2]);
        assert_eq!(progress.burned(&database, time(NOW)), [2]);
    }

    #[test]
    fn changes_survive_a_restart_and_a_sync() {
        let directory =
            std::env::temp_dir().join(format!("wanikani-tui-progress-{}", std::process::id()));
        let path = directory.join("progress.json");
        let mut stored = progress(1);
        review(&mut stored, 0, NOW);
        write(&path, &stored.json()).unwrap();

        let (mut loaded, warning) = Progress::load(&path).unwrap();
        assert!(warning.is_none());
        assert_eq!(loaded.changes().len(), 1);
        assert!(reviews(&loaded, "2026-03-01T17:00:00Z").is_empty());
        loaded.merge(vec![assignment(1, 1, DUE, NOW)], None);
        assert!(reviews(&loaded, "2026-03-01T17:00:00Z").is_empty());

        fs::write(&path, "{").unwrap();
        let (empty, warning) = Progress::load(&path).unwrap();
        assert!(!empty.is_synced() && warning.is_some());
        assert_eq!(
            fs::read_to_string(path.with_extension("broken")).unwrap(),
            "{"
        );
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn studying_is_recorded_once() {
        let mut progress = progress(1);
        let date = time(NOW).with_timezone(&Local).date_naive();
        review(&mut progress, 1, NOW);
        progress.add(1, String::new(), None, ChangeKind::StartLesson, time(NOW));
        let synonym = ChangeKind::AddSynonym("a".to_string());
        progress.add(1, String::new(), None, synonym, time(NOW));
        // Neither predicting nor sending a change repeats it.
        progress.merge(vec![assignment(1, 1, DUE, NOW)], None);
        progress.finish(0, None);

        let stored: Progress = serde_json::from_slice(&progress.json()).unwrap();
        let day = stored.history.day(date);
        assert_eq!((day.reviews, day.correct, day.lessons), (1, 0, 1));
        assert_eq!(stored.history.mistakes(time(NOW)), [1]);
    }

    #[test]
    fn synonyms_are_known_before_and_after_they_are_sent() {
        let material = |subject_id, at: &str, synonyms: &[&str]| StudyMaterial {
            id: subject_id + 500,
            data_updated_at: Some(time(at)),
            data: StudyMaterialData {
                subject_id,
                meaning_synonyms: synonyms.iter().map(|synonym| synonym.to_string()).collect(),
            },
        };
        let mut progress = progress(2);
        progress.merge_study_materials(
            vec![material(1, NOW, &["single minded"])],
            Some(NOW.to_string()),
        );
        assert_eq!(progress.study_materials_updated_at.as_deref(), Some(NOW));
        assert_eq!(progress.meaning_synonyms(1), ["single minded"]);
        assert!(progress.meaning_synonyms(2).is_empty());

        // Waiting to be sent, then sent.
        let synonym = ChangeKind::AddSynonym("leg".to_string());
        progress.add(2, String::new(), None, synonym, time(NOW));
        assert_eq!(progress.meaning_synonyms(2), ["leg"]);
        progress.finish(0, None);
        assert_eq!(progress.meaning_synonyms(2), ["leg"]);
        let stored: Progress = serde_json::from_slice(&progress.json()).unwrap();
        assert_eq!(stored.meaning_synonyms(2), ["leg"]);

        // An older report does not replace a newer one.
        progress.merge_study_materials(
            vec![
                material(2, DUE, &["leg", "foot"]),
                material(1, "2026-02-27T10:00:00Z", &[]),
            ],
            None,
        );
        assert_eq!(progress.meaning_synonyms(1), ["single minded"]);
        assert_eq!(progress.meaning_synonyms(2), ["leg", "foot"]);
        assert_eq!(progress.study_materials_updated_at.as_deref(), Some(NOW));
    }

    fn statistic(subject_id: u64, at: &str, incorrect: u64, streak: u64) -> ReviewStatistic {
        ReviewStatistic {
            data_updated_at: Some(time(at)),
            data: ReviewStatisticData {
                subject_id,
                meaning_correct: 5,
                meaning_incorrect: 0,
                meaning_current_streak: 5,
                reading_incorrect: incorrect,
                reading_current_streak: streak,
            },
        }
    }

    #[test]
    fn the_history_includes_what_wanikani_reports() {
        let mut progress = progress(1);
        let date = |at: &str| time(at).with_timezone(&Local).date_naive();
        assert_eq!(progress.assignments_updated_at(), None);
        progress.merge_statistics(
            vec![
                statistic(1, NOW, 2, 1),
                statistic(2, NOW, 2, 3),
                statistic(3, "2026-02-27T10:00:00Z", 0, 5),
            ],
            Some(NOW.to_string()),
        );
        assert_eq!(progress.assignments_updated_at(), Some(DUE.to_string()));
        // Reviewed in this app too.
        review(&mut progress, 1, NOW);

        let history = progress.study_history();
        let day = history.day(date(NOW));
        assert_eq!((day.reviews, day.correct), (2, 1));
        assert_eq!(history.mistakes(time(NOW)), [1]);
        assert!(history.is_studied(date("2026-02-27T10:00:00Z")));
        // The lesson of the assignment.
        assert_eq!(history.day(date("2026-01-01T00:00:00Z")).lessons, 1);
    }

    #[test]
    fn progress_from_before_there_was_a_history_is_read() {
        let mut json: serde_json::Value = serde_json::from_slice(&progress(1).json()).unwrap();
        json.as_object_mut().unwrap().remove("history").unwrap();
        let loaded: Progress = serde_json::from_value(json).unwrap();
        assert_eq!(reviews(&loaded, NOW), [1]);
    }

    #[test]
    fn upcoming_reviews_are_those_that_are_not_due() {
        let progress = progress(1);
        let upcoming = |now| progress.upcoming_reviews(&Database::default(), time(now));
        assert_eq!(upcoming("2026-03-01T09:59:00Z"), [time(DUE)]);
        assert!(upcoming(DUE).is_empty());
    }

    #[test]
    fn older_reports_do_not_replace_newer_ones() {
        let mut progress = progress(1);
        review(&mut progress, 0, NOW);
        let result = assignment(1, 2, "2026-03-01T18:00:00Z", "2026-03-01T10:41:00Z");
        progress.finish(0, Some(result));
        progress.merge(vec![assignment(1, 1, DUE, DUE)], None);
        assert!(progress.changes().is_empty());
        assert!(reviews(&progress, NOW).is_empty());
    }

    #[test]
    fn changes_to_a_subject_are_sent_in_order() {
        let mut progress = progress(1);
        review(&mut progress, 0, NOW);
        review(&mut progress, 0, "2026-03-01T18:30:00Z");
        let next = |progress: &Progress, now| progress.next_change(time(now)).map(|c| c.id);
        assert_eq!(next(&progress, "2026-03-01T20:00:00Z"), Some(0));

        // WaniKani counts from when it got the first review, so it does not accept the second yet.
        let scheduled = || assignment(1, 2, "2026-03-02T04:00:00Z", "2026-03-01T20:00:00Z");
        progress.finish(0, Some(scheduled()));
        assert_eq!(progress.reject(1, Some(scheduled())), Rejection::Held);
        assert_eq!(next(&progress, "2026-03-01T20:00:00Z"), None);
        assert_eq!(next(&progress, "2026-03-02T04:00:00Z"), Some(1));
        assert!(reviews(&progress, "2026-03-02T05:00:00Z").is_empty());

        // If it is rejected again, it was reviewed elsewhere.
        let elsewhere = assignment(1, 3, "2026-03-03T04:00:00Z", "2026-03-02T04:01:00Z");
        assert_eq!(progress.reject(1, Some(elsewhere)), Rejection::AlreadyDone);
        assert!(progress.changes().is_empty());
    }

    #[test]
    fn accepted_changes_stay_if_the_result_is_unknown() {
        let mut progress = progress(1);
        review(&mut progress, 0, NOW);
        progress.finish(0, None);
        assert!(progress.changes().is_empty());
        assert!(reviews(&progress, "2026-03-01T17:59:00Z").is_empty());
        assert_eq!(reviews(&progress, "2026-03-01T18:00:00Z"), [1]);
    }

    #[test]
    fn rejected_changes_are_undone() {
        let mut progress = progress(1);
        review(&mut progress, 0, NOW);
        let due = || Some(assignment(1, 1, DUE, DUE));
        assert_eq!(progress.reject(0, due()), Rejection::Held);
        assert_eq!(progress.next_change(time(NOW)).unwrap().id, 0);
        assert!(reviews(&progress, NOW).is_empty());
        assert_eq!(progress.reject(0, due()), Rejection::Lost);
        assert_eq!(reviews(&progress, NOW), [1]);
    }

    #[test]
    fn access_depends_on_the_subscription_and_vacation() {
        let account = |json: &str| serde_json::from_str::<Account>(json).unwrap();
        let mut progress = progress(1);
        let mut database = Database::default();
        let subject = r#"{"id":1,"object":"kanji","data":{"slug":"輪","level":10}}"#;
        database.merge(vec![serde_json::from_str(subject).unwrap()], None);
        let cases = [
            (
                r#""subscription":{"max_level_granted":60,"period_ends_at":null}"#,
                1,
            ),
            (r#""subscription":{"max_level_granted":3}"#, 0),
            (
                r#""subscription":{"max_level_granted":60,"period_ends_at":"2026-02-01T00:00:00Z"}"#,
                0,
            ),
            (r#""current_vacation_started_at":"2026-02-01T00:00:00Z""#, 0),
        ];
        for (json, count) in cases {
            let json = format!(r#"{{"id":"a","username":"b",{json}}}"#);
            progress.account = Some(account(&json));
            assert_eq!(
                progress.reviews(&database, time(NOW)).len(),
                count,
                "{json}"
            );
        }
    }
}

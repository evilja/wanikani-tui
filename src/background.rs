//! Talks to WaniKani on other threads, so that the interface never waits for the network.

use std::error::Error;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use chrono::{DateTime, Duration, Utc};

use crate::database::Database;
use crate::progress::{
    self, Account, Assignment, Change, ChangeKind, ReviewStatistic, SrsSystem, StudyMaterial,
};
use crate::{ApiError, AppResult, WaniKaniClient};

/// Changes older than this are sent with the time they were made. For others WaniKani's clock is
/// used, in case the one here is off.
const PROMPT: Duration = Duration::minutes(2);

/// A change to send to WaniKani.
pub struct Job {
    pub client: WaniKaniClient,
    pub change: Change,
    pub assignment_id: Option<u64>,
}

pub enum Event {
    JobFinished {
        change_id: u64,
        result: Result<Option<Assignment>, Failure>,
    },
    Database(Arc<Database>),
    Progress {
        session: u64,
        download: Box<Download>,
    },
    SyncFinished {
        session: u64,
        result: Result<(), Failure>,
    },
    /// Why the progress could not be stored.
    NotStored(String),
    /// Why the command of a button failed.
    ButtonFailed(String),
}

pub struct Download {
    pub account: Account,
    pub systems: Vec<SrsSystem>,
    pub assignments: Vec<Assignment>,
    pub updated_at: Option<String>,
    pub statistics: Vec<ReviewStatistic>,
    pub statistics_updated_at: Option<String>,
    pub study_materials: Vec<StudyMaterial>,
    pub study_materials_updated_at: Option<String>,
}

#[derive(Debug)]
pub enum Failure {
    /// WaniKani could not be reached.
    Connection,
    /// The token is not valid.
    Unauthorized,
    /// It may work later.
    Temporary(String),
    /// It will not work later either. Has the actual state of the assignment, if there is one.
    Rejected(String, Option<Box<Assignment>>),
}

impl Failure {
    pub fn new(error: &(dyn Error + 'static)) -> Self {
        if let Some(error) = error.downcast_ref::<ApiError>() {
            return match error.status {
                None => Self::Connection,
                Some(401) => Self::Unauthorized,
                Some(400 | 404 | 422) => Self::Rejected(error.to_string(), None),
                Some(_) => Self::Temporary(error.to_string()),
            };
        }
        match error.downcast_ref::<io::Error>() {
            Some(error) if error.kind() != io::ErrorKind::InvalidData => Self::Connection,
            _ => Self::Rejected(error.to_string(), None),
        }
    }
}

impl Job {
    fn run(&self) -> Result<Option<Assignment>, Failure> {
        let failed = |error: Box<dyn Error>| Failure::new(error.as_ref());
        let message = match self.send() {
            Ok(assignment) => return Ok(assignment),
            Err(error) => match failed(error) {
                Failure::Rejected(message, _) => message,
                failure => return Err(failure),
            },
        };
        let assignment = match (&self.change.kind, self.assignment_id) {
            (ChangeKind::AddSynonym(_), _) | (_, None) => None,
            (_, Some(id)) => Some(Box::new(self.client.assignment(id).map_err(failed)?)),
        };
        Err(Failure::Rejected(message, assignment))
    }

    fn send(&self) -> AppResult<Option<Assignment>> {
        let change = &self.change;
        match &change.kind {
            ChangeKind::Review {
                incorrect_meaning_answers,
                incorrect_reading_answers,
            } => self.client.create_review(
                change.subject_id,
                *incorrect_meaning_answers,
                *incorrect_reading_answers,
                self.time(),
            ),
            ChangeKind::StartLesson => {
                let id = self.assignment_id.ok_or("it has no assignment")?;
                self.client.start_assignment(id, self.time()).map(Some)
            }
            ChangeKind::AddSynonym(synonym) => {
                self.client
                    .add_meaning_synonym(change.subject_id, synonym)?;
                Ok(None)
            }
        }
    }

    fn time(&self) -> Option<DateTime<Utc>> {
        let change = &self.change;
        let is_late = Utc::now() - change.at > PROMPT && change.hold_until.is_none();
        is_late.then_some(change.at)
    }
}

/// Starts a thread that runs jobs one at a time, in order.
pub fn spawn_worker(events: Sender<Event>) -> Sender<Job> {
    let (sender, jobs) = mpsc::channel();
    thread::spawn(move || work(&jobs, &events));
    sender
}

fn work(jobs: &Receiver<Job>, events: &Sender<Event>) {
    for job in jobs {
        let finished = Event::JobFinished {
            change_id: job.change.id,
            result: job.run(),
        };
        if events.send(finished).is_err() {
            return;
        }
    }
}

/// Stores the progress on a thread, as it can take a moment and happens after every answer.
pub struct Saver {
    path: PathBuf,
    versions: Sender<Vec<u8>>,
    thread: JoinHandle<()>,
}

impl Saver {
    pub fn new(path: PathBuf, events: Sender<Event>) -> Self {
        let (versions, received) = mpsc::channel::<Vec<u8>>();
        let target = path.clone();
        let thread = thread::spawn(move || {
            for mut version in &received {
                // Only the newest one matters.
                while let Ok(newer) = received.try_recv() {
                    version = newer;
                }
                if let Err(error) = progress::write(&target, &version) {
                    let _ = events.send(Event::NotStored(error.to_string()));
                }
            }
        });
        Self {
            path,
            versions,
            thread,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn save(&self, json: Vec<u8>) {
        let _ = self.versions.send(json);
    }

    /// Waits until everything is stored.
    pub fn finish(self) {
        drop(self.versions);
        let _ = self.thread.join();
    }
}

/// What to update. Files are only used if there is a path.
pub struct Sync {
    /// The login that this is for.
    pub session: u64,
    pub client: WaniKaniClient,
    pub database: Arc<Database>,
    pub database_path: Option<PathBuf>,
    /// When the newest known assignment was updated.
    pub updated_at: Option<String>,
    /// When the newest known review statistic was updated.
    pub statistics_updated_at: Option<String>,
    /// When the newest known study material was updated.
    pub study_materials_updated_at: Option<String>,
}

/// Starts a thread that loads the stored subjects, if there are none yet, and downloads what changed.
pub fn spawn_sync(sync: Sync, events: Sender<Event>) {
    thread::spawn(move || {
        let session = sync.session;
        let result = sync
            .run(&events)
            .map_err(|error| Failure::new(error.as_ref()));
        let _ = events.send(Event::SyncFinished { session, result });
    });
}

impl Sync {
    fn run(self, events: &Sender<Event>) -> AppResult<()> {
        let mut database = self.database;
        if let (true, Some(path)) = (database.is_empty(), &self.database_path) {
            database = Arc::new(Database::load(path));
            let _ = events.send(Event::Database(database.clone()));
        }

        let client = &self.client;
        let account = client.user()?;
        let systems = client.srs_systems()?;
        let (assignments, updated_at) = client.updated_assignments(self.updated_at.as_deref())?;
        let (statistics, statistics_updated_at) =
            client.updated_statistics(self.statistics_updated_at.as_deref())?;
        let (study_materials, study_materials_updated_at) =
            client.updated_study_materials(self.study_materials_updated_at.as_deref())?;
        let download = Box::new(Download {
            account,
            systems,
            assignments,
            updated_at,
            statistics,
            statistics_updated_at,
            study_materials,
            study_materials_updated_at,
        });
        let _ = events.send(Event::Progress {
            session: self.session,
            download,
        });

        let (subjects, updated_at) = client.updated_subjects(database.updated_at.as_deref())?;
        if !subjects.is_empty() {
            let mut database = Database::clone(&database);
            database.merge(subjects, updated_at);
            let database = Arc::new(database);
            let _ = events.send(Event::Database(database.clone()));
            if let Some(path) = &self.database_path {
                // Not an `io::Error`, which would look like a connection problem.
                database.save(path).map_err(|error| error.to_string())?;
            }
        }
        Ok(())
    }
}

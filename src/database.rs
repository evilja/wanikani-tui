//! A local copy of all WaniKani subjects, so that sessions start without downloading anything.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{ApiResource, SubjectData};

/// Increase this when `SubjectData` gets new fields, so that old copies are downloaded again.
const VERSION: u32 = 3;

#[derive(Clone, Serialize, Deserialize)]
pub struct Database {
    version: u32,
    /// When the newest subject was updated, as reported by WaniKani.
    pub updated_at: Option<String>,
    subjects: HashMap<u64, ApiResource<SubjectData>>,
}

impl Default for Database {
    fn default() -> Self {
        Self {
            version: VERSION,
            updated_at: None,
            subjects: HashMap::new(),
        }
    }
}

impl Database {
    /// Loads the copy at `path`. Returns an empty database if there is no usable one.
    pub fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|json| serde_json::from_slice::<Self>(&json).ok())
            .map(Self::upgrade)
            .unwrap_or_default()
    }

    /// Keeps an old copy usable until it is downloaded again, as there may be no connection now.
    fn upgrade(mut self) -> Self {
        if self.version != VERSION {
            self.version = VERSION;
            self.updated_at = None;
        }
        self
    }

    /// Replaces the copy at `path` in one step, so that it is never left half written.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = path.with_extension("tmp");
        fs::write(&temporary, serde_json::to_vec(self)?)?;
        fs::rename(&temporary, path)
    }

    pub fn merge(&mut self, subjects: Vec<ApiResource<SubjectData>>, updated_at: Option<String>) {
        self.subjects
            .extend(subjects.into_iter().map(|subject| (subject.id, subject)));
        self.updated_at = updated_at.or(self.updated_at.take());
    }

    pub fn is_empty(&self) -> bool {
        self.subjects.is_empty()
    }

    pub fn subject(&self, id: u64) -> Option<&ApiResource<SubjectData>> {
        self.subjects.get(&id)
    }

    /// The kanji written with `characters`, if there is one.
    pub fn kanji(&self, characters: &str) -> Option<&ApiResource<SubjectData>> {
        self.subjects
            .values()
            .find(|subject| subject.object == "kanji" && subject.characters() == Some(characters))
    }
}

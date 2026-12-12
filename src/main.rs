mod background;
mod config;
mod curses;
mod database;
mod effects;
mod fonts;
mod history;
mod keys;
mod pixel;
mod progress;
mod sixel;
// From neocrystal, as it is.
#[allow(clippy::all)]
mod tui_ir;
mod ui;
mod widgets;

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use wana_kana::ConvertJapanese;

use background::{Download, Event as BackgroundEvent, Failure, Job, Saver};
use config::{Action, Button, Keymap};
use curses::Terminal;
use database::Database;
use keys::{KeyCode, KeyEvent, KeyModifiers};
use progress::{
    Account, Assignment, ChangeKind, Progress, Rejection, ReviewStatistic, SrsSystem, StudyMaterial,
};
use ui::{
    Alignment, Block, BorderType, Borders, Clear, Color, Constraint, Direction, Frame, Layout,
    Line, Modifier, Paragraph, Picture, Rect, Span, Style,
};
use widgets::{Dashboard, Forecast, Mistake};

const API_BASE: &str = "https://api.wanikani.com/v2";

/// The status line on screens that show a subject, borderless to leave the subject more room.
const STATUS_HEIGHT: u16 = 1;
const ANSWER_HEIGHT: u16 = 3;
/// Fits the answer box. Feedback may cover part of the subject if it needs more.
const QUIZ_PANELS_HEIGHT: u16 = ANSWER_HEIGHT;

const NOTIFICATION_DURATION: Duration = Duration::from_secs(1);
const NOTIFICATION_HEIGHT: u16 = 3;
const BURNED_STAGE: u64 = 9;

/// How many items an extra study session has at most.
const EXTRA_STUDY_SIZE: usize = 50;
/// How long ago lessons count as recent in extra study.
const RECENT_LESSONS: chrono::Duration = chrono::Duration::days(7);

/// How long to wait before trying to reach WaniKani again.
const RECONNECT_DELAY: Duration = Duration::from_secs(30);
/// How often to download what changed elsewhere.
const SYNC_INTERVAL: Duration = Duration::from_secs(30 * 60);

const RETRIES: u32 = 3;
const RETRY_DELAY: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 1000 });

/// How often to redraw while something moves, and how long to wait for input otherwise.
const ANIMATION_FRAME: Duration = Duration::from_millis(33);
const IDLE_FRAME: Duration = Duration::from_millis(250);

// From the 256-color palette, as not all terminals support RGB colors.
const SUBJECT_INK: Color = Color::Indexed(231); // #ffffff
const RADICAL_COLOR: Color = Color::Indexed(25); // #005faf
const KANJI_COLOR: Color = Color::Indexed(161); // #d7005f
const VOCABULARY_COLOR: Color = Color::Indexed(91); // #8700af

type AppResult<T> = Result<T, Box<dyn Error>>;

fn main() -> AppResult<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--lsconf") => {
            list_config();
            return Ok(());
        }
        Some("--lsfonts") => {
            list_fonts();
            return Ok(());
        }
        _ => {}
    }
    let mut terminal = Terminal::start();
    TuiApp::new(load_stored_token(), Storage::for_user()).run(&mut terminal)
}

/// Prints every setting with its value, and what is wrong in the files to stderr.
fn list_config() {
    let Some(dir) = config::config_dir() else {
        eprintln!("Could not find HOME for the settings.");
        println!("{}", config::list(&config::Config::default()));
        return;
    };
    let (config, problems) = config::load(&dir);
    println!(
        "# The settings and their values. Change them in *.conf files in {}.\n",
        dir.display()
    );
    println!("{}", config::list(&config));
    for problem in problems {
        eprintln!("{problem}");
    }
}

/// Prints the fonts that can draw subjects, for the `font` setting.
fn list_fonts() {
    println!(
        "# Fonts with Japanese characters, for sixel images. Set one in a .conf file by its name,\n\
         # with a style if you like, such as font = Noto Serif JP Bold.\n\
         # font = kuronuri is the pixel font that is built in."
    );
    for (family, styles) in fonts::japanese_families() {
        println!("{family}: {}", styles.join(", "));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Login,
    Menu,
    Limit(SessionMode),
    LessonStudy,
    LessonQuiz,
    ReviewQuiz,
    /// Choosing what to practice.
    ExtraStudy,
    ExtraStudyQuiz,
    Done(SessionMode),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionMode {
    Lessons,
    Reviews,
    /// Practice that does not change SRS stages.
    ExtraStudy,
}

/// What can be practiced in extra study.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtraStudy {
    RecentLessons,
    RecentMistakes,
    Burned,
}

impl ExtraStudy {
    const ALL: [ExtraStudy; 3] = [
        ExtraStudy::RecentLessons,
        ExtraStudy::RecentMistakes,
        ExtraStudy::Burned,
    ];

    fn action(self) -> Action {
        match self {
            ExtraStudy::RecentLessons => Action::RecentLessons,
            ExtraStudy::RecentMistakes => Action::RecentMistakes,
            ExtraStudy::Burned => Action::Burned,
        }
    }

    fn label(self) -> &'static str {
        match self {
            ExtraStudy::RecentLessons => "Recent lessons",
            ExtraStudy::RecentMistakes => "Recent mistakes",
            ExtraStudy::Burned => "Burned items",
        }
    }

    fn description(self) -> &'static str {
        match self {
            ExtraStudy::RecentLessons => "past 7 days",
            ExtraStudy::RecentMistakes => "past 24 hours",
            ExtraStudy::Burned => "at random",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Question {
    Meaning,
    Reading,
}

impl Question {
    /// Whether `character` can be typed in an answer. Readings are typed as romaji or kana.
    fn allows(self, character: char) -> bool {
        match self {
            Question::Meaning => is_meaning_character(character),
            Question::Reading => {
                character.is_ascii_alphabetic()
                    || matches!(character, '-' | '\'')
                    || is_standard_kana(character)
            }
        }
    }

    /// Says how answers are written, for when one is not.
    fn script_hint(self) -> &'static str {
        match self {
            Question::Meaning => "Type the meaning in Latin letters.",
            Question::Reading => "Type the reading in kana.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeedbackAction {
    ContinueQuestion,
    NextLessonQuestion,
    NextLesson,
    NextReviewQuestion,
    SubmitReview,
}

#[derive(Debug, Clone)]
struct Feedback {
    shown_at: Instant,
    /// The streak before this answer, restored if the user overrides a wrong grade.
    previous_streak: usize,
    correct: bool,
    typo_accepted: bool,
    typed: String,
    expected: Vec<String>,
    action: FeedbackAction,
    question: Question,
    /// Whether the result has been queued for saving.
    is_saved: bool,
}

/// How far an item got before it was put off until later in the session.
struct Postponed {
    question: Question,
    incorrect_meaning_answers: u32,
    incorrect_reading_answers: u32,
}

/// A message shown for a moment on top of whatever screen is open.
struct Notification {
    shown_at: Instant,
    title: &'static str,
    message: String,
    color: Color,
}

impl Notification {
    fn is_visible(&self) -> bool {
        self.shown_at.elapsed() < NOTIFICATION_DURATION
    }
}

/// The SRS stages of an item before and after a review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SrsChange {
    from: u64,
    to: u64,
}

impl SrsChange {
    fn is_level_up(self) -> bool {
        self.to > self.from
    }

    fn notification(self, subject: &str) -> Notification {
        Notification {
            shown_at: Instant::now(),
            title: if self.to >= BURNED_STAGE {
                "BURNED!"
            } else {
                "LEVEL UP!"
            },
            message: format!(
                "{subject}  {} → {}",
                srs_stage_name(self.from),
                srs_stage_name(self.to)
            ),
            color: srs_stage_color(self.to),
        }
    }
}

fn srs_stage_name(stage: u64) -> &'static str {
    match stage {
        0 => "Lesson",
        1 => "Apprentice I",
        2 => "Apprentice II",
        3 => "Apprentice III",
        4 => "Apprentice IV",
        5 => "Guru I",
        6 => "Guru II",
        7 => "Master",
        8 => "Enlightened",
        _ => "Burned",
    }
}

fn srs_stage_color(stage: u64) -> Color {
    match stage {
        0..=4 => Color::Indexed(162), // #d70087
        5 | 6 => Color::Indexed(91),  // #8700af
        7 => Color::Indexed(26),      // #005fd7
        8 => Color::Indexed(31),      // #0087af
        _ => Color::Indexed(130),     // #af5f00
    }
}

/// Where things are kept. Nothing is stored without paths.
#[derive(Default)]
struct Storage {
    progress: Option<PathBuf>,
    subjects: Option<PathBuf>,
    /// The folder with the `*.conf` files of settings and buttons.
    config: Option<PathBuf>,
}

impl Storage {
    fn for_user() -> Self {
        Self {
            progress: storage_path("progress.json").ok(),
            subjects: storage_path("subjects.json").ok(),
            config: config::config_dir(),
        }
    }
}

struct TuiApp {
    client: Option<WaniKaniClient>,
    /// Counts logins, to tell apart what they downloaded.
    session: u64,
    /// The token that the stored progress was made with.
    stored_token: Option<String>,
    /// Whether WaniKani confirmed whose token it is. Nothing is sent before that.
    is_verified: bool,
    is_token_rejected: bool,
    is_offline: bool,
    /// When to try again after a problem.
    retry_at: Option<Instant>,
    synced_at: Option<Instant>,
    /// Whether something was sent that may have had further effects.
    is_outdated: bool,
    progress: Progress,
    saver: Option<Saver>,
    database_path: Option<PathBuf>,
    /// The change that is being sent.
    sending: Option<u64>,
    screen: Screen,
    token_input: String,
    limit_input: String,
    answer_input: String,
    error: Option<String>,
    status: Option<String>,
    subjects: Vec<ApiResource<SubjectData>>,
    subject_index: usize,
    lesson_study_index: usize,
    question: Question,
    feedback: Option<Feedback>,
    /// Asks for another answer without grading, such as the on'yomi when the kun'yomi was typed.
    answer_hint: Option<String>,
    incorrect_meaning_answers: u32,
    incorrect_reading_answers: u32,
    /// Items to ask again later, by subject.
    postponed: HashMap<u64, Postponed>,
    correct_answers: usize,
    total_answers: usize,
    streak: usize,
    best_streak: usize,
    level_ups: usize,
    notification: Option<Notification>,
    database: Arc<Database>,
    is_syncing: bool,
    jobs: Sender<Job>,
    events: Receiver<BackgroundEvent>,
    event_sender: Sender<BackgroundEvent>,
    should_quit: bool,
    /// Quit without waiting for changes to be sent.
    force_quit: bool,
    /// Run a command with the subject that is shown.
    buttons: Vec<Button>,
    /// Study with flashcards that the user grades instead of typing answers.
    anki: bool,
    keys: Keymap,
    /// Whether the flashcard shows its answer.
    is_card_revealed: bool,
    sixel: config::Sixel,
    font: Option<String>,
    /// Whether subjects are drawn as pictures, which the terminal shows as images.
    has_pictures: bool,
    /// Save a debug report once the screen is drawn, with what is on it.
    wants_debug: bool,
}

impl TuiApp {
    fn new(stored_token: Option<String>, storage: Storage) -> Self {
        let (event_sender, events) = mpsc::channel();
        let mut error = None;
        let mut saver = None;
        let mut progress = Progress::default();
        match storage.progress.as_deref().map(Progress::load) {
            Some(Ok((loaded, warning))) => {
                progress = loaded;
                error = warning;
                saver = storage
                    .progress
                    .map(|path| Saver::new(path, event_sender.clone()));
            }
            // Not saved later either, as that would replace what could not be read.
            Some(Err(err)) => error = Some(format!("Could not read the stored progress: {err}")),
            None => {}
        }
        let mut config = config::Config::default();
        if let Some(dir) = storage.config.as_deref() {
            let problems;
            (config, problems) = config::load(dir);
            if !problems.is_empty() && error.is_none() {
                error = Some(format!(
                    "Some settings were skipped: {}",
                    problems.join("; ")
                ));
            }
        }
        let status = stored_token.as_ref().map(|_| {
            let submit = config.keys.first(Action::Submit);
            format!("Press {submit} to sign in with the saved token.")
        });
        Self {
            client: None,
            session: 0,
            stored_token: stored_token.clone(),
            is_verified: false,
            is_token_rejected: false,
            is_offline: false,
            retry_at: None,
            synced_at: None,
            is_outdated: false,
            progress,
            saver,
            database_path: storage.subjects,
            sending: None,
            screen: Screen::Login,
            token_input: stored_token.unwrap_or_default(),
            limit_input: String::new(),
            answer_input: String::new(),
            error,
            status,
            subjects: Vec::new(),
            subject_index: 0,
            lesson_study_index: 0,
            question: Question::Meaning,
            feedback: None,
            answer_hint: None,
            incorrect_meaning_answers: 0,
            incorrect_reading_answers: 0,
            postponed: HashMap::new(),
            correct_answers: 0,
            total_answers: 0,
            streak: 0,
            best_streak: 0,
            level_ups: 0,
            notification: None,
            database: Arc::default(),
            is_syncing: false,
            jobs: background::spawn_worker(event_sender.clone()),
            events,
            event_sender,
            should_quit: false,
            force_quit: false,
            buttons: config.buttons,
            anki: config.anki,
            keys: config.keys,
            is_card_revealed: false,
            sixel: config.sixel,
            font: config.font,
            has_pictures: false,
            wants_debug: false,
        }
    }

    fn run(mut self, terminal: &mut Terminal) -> AppResult<()> {
        let (graphics, problem) = sixel::Graphics::start(self.sixel, self.font.as_deref());
        self.has_pictures = graphics.is_some();
        terminal.graphics = graphics;
        if let Some(problem) = problem {
            self.error.get_or_insert(problem);
        }
        // Nothing has been asked for yet, so what came is not keys, such as the rest of a reply
        // to the questions about sixel images.
        terminal.discard_input();
        loop {
            while let Ok(event) = self.events.try_recv() {
                self.handle_background_event(event);
            }
            self.work();
            let (width, height) = terminal.size();
            let mut frame = Frame::new(width, height);
            self.render(&mut frame);
            terminal.draw(frame);
            if std::mem::take(&mut self.wants_debug) {
                self.save_debug(terminal);
                continue;
            }
            if self.force_quit || (self.should_quit && !self.is_sending()) {
                if let Some(saver) = self.saver {
                    saver.finish();
                }
                return Ok(());
            }

            let is_waiting = self.is_sending() || self.is_syncing;
            let frame = if self.is_animating() || is_waiting {
                ANIMATION_FRAME
            } else {
                IDLE_FRAME
            };
            // Pasted text comes as keys.
            if let Some(key) = terminal.read_key(frame) {
                self.handle_key(key);
            }
        }
    }

    /// Writes what the system, the terminal and the app say about the screen to a file.
    fn save_debug(&mut self, terminal: &Terminal) {
        let report = self.debug_report(terminal);
        let saved = storage_path("debug.txt").and_then(|path| {
            fs::write(&path, report)?;
            Ok(path)
        });
        match saved {
            Ok(path) => {
                self.error = None;
                self.status = Some(format!("Saved debug info to {}.", path.display()));
            }
            Err(err) => self.error = Some(format!("Could not save debug info: {err}")),
        }
    }

    fn debug_report(&self, terminal: &Terminal) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(out, "# wanikani-tui debug report");
        let _ = writeln!(out, "time: {}", Local::now().to_rfc3339());
        let _ = writeln!(out, "version: {}", env!("CARGO_PKG_VERSION"));
        let uname = std::process::Command::new("uname")
            .arg("-srm")
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string());
        let _ = writeln!(
            out,
            "system: {} {} ({})",
            std::env::consts::OS,
            std::env::consts::ARCH,
            uname.as_deref().unwrap_or("uname failed")
        );

        let _ = writeln!(out, "\n## environment");
        // Only what names the terminal. Variables that are set but could hold something
        // personal, such as an address, are only said to be set.
        for name in [
            "TERM",
            "TERM_PROGRAM",
            "TERM_PROGRAM_VERSION",
            "LC_TERMINAL",
            "LC_TERMINAL_VERSION",
            "COLORTERM",
            "VTE_VERSION",
            "KONSOLE_VERSION",
            "WEZTERM_VERSION",
            "ESCDELAY",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
        ] {
            if let Ok(value) = std::env::var(name) {
                let _ = writeln!(out, "{name}={value}");
            }
        }
        for name in [
            "TMUX",
            "STY",
            "SSH_TTY",
            "WT_SESSION",
            "WEZTERM_PANE",
            "ITERM_SESSION_ID",
        ] {
            if std::env::var_os(name).is_some() {
                let _ = writeln!(out, "{name} is set");
            }
        }

        let _ = writeln!(out, "\n## app");
        let _ = writeln!(out, "screen: {:?}", self.screen);
        let _ = writeln!(out, "sixel setting: {}", self.sixel);
        let _ = writeln!(out, "font setting: {:?}", self.font);
        if let Some(name) = &self.font {
            let _ = writeln!(out, "font found: {:?}", fonts::find(name));
        }
        let _ = writeln!(out, "pictures on: {}", self.has_pictures);
        if let Some(error) = &self.error {
            let _ = writeln!(out, "error shown: {error}");
        }
        let _ = writeln!(out, "{}", terminal.report());

        let _ = writeln!(out, "\n## sixel");
        match &terminal.graphics {
            Some(graphics) => out.push_str(&graphics.report()),
            None => out.push_str("off\n"),
        }

        let _ = writeln!(out, "\n## terminal");
        out.push_str(&sixel::terminal_report());
        out
    }

    fn is_animating(&self) -> bool {
        let is_celebrating = self
            .celebration_elapsed()
            .is_some_and(|elapsed| elapsed < effects::FLASH);
        is_celebrating || self.visible_notification().is_some()
    }

    /// Time since the correct answer that is being shown, if any.
    fn celebration_elapsed(&self) -> Option<Duration> {
        let feedback = self.feedback.as_ref()?;
        feedback.correct.then(|| feedback.shown_at.elapsed())
    }

    fn visible_notification(&self) -> Option<&Notification> {
        self.notification
            .as_ref()
            .filter(|notification| notification.is_visible())
    }

    fn render(&self, frame: &mut Frame) {
        match self.screen {
            Screen::Login => self.render_login(frame),
            Screen::Menu => self.render_menu(frame),
            Screen::Limit(mode) => self.render_limit(frame, mode),
            Screen::LessonStudy => self.render_lesson_study(frame),
            Screen::LessonQuiz => self.render_quiz(frame, SessionMode::Lessons),
            Screen::ReviewQuiz => self.render_quiz(frame, SessionMode::Reviews),
            Screen::ExtraStudy => self.render_extra_study(frame),
            Screen::ExtraStudyQuiz => self.render_quiz(frame, SessionMode::ExtraStudy),
            Screen::Done(mode) => self.render_done(frame, mode),
        }
        if self.should_quit && self.is_sending() {
            let saving = Notification {
                shown_at: Instant::now(),
                title: "SENDING",
                message: format!("{} left. Ctrl+C sends them next time.", self.unsent()),
                color: Color::Indexed(130),
            };
            render_notification(frame, &saving);
        } else if let Some(notification) = self.visible_notification() {
            render_notification(frame, notification);
        }
    }

    fn handle_background_event(&mut self, event: BackgroundEvent) {
        match event {
            BackgroundEvent::JobFinished { change_id, result } => {
                self.sending = None;
                self.finish_change(change_id, result);
            }
            BackgroundEvent::Database(database) => self.database = database,
            BackgroundEvent::Progress { session, download } => {
                if session == self.session {
                    self.handle_download(*download);
                }
            }
            BackgroundEvent::SyncFinished { session, result } => {
                if session == self.session {
                    self.is_syncing = false;
                    match result {
                        Ok(()) => self.synced_at = Some(Instant::now()),
                        Err(failure) => {
                            self.is_outdated = true;
                            self.handle_failure(failure);
                        }
                    }
                }
            }
            BackgroundEvent::NotStored(message) => {
                self.error = Some(format!("Could not store the progress: {message}"));
                self.should_quit = false;
            }
            BackgroundEvent::ButtonFailed(message) => self.error = Some(message),
        }
    }

    fn finish_change(&mut self, id: u64, result: Result<Option<Assignment>, Failure>) {
        let Some(change) = self.progress.change(id) else {
            return;
        };
        let what = match change.kind {
            ChangeKind::Review { .. } => "review",
            ChangeKind::StartLesson => "lesson",
            ChangeKind::AddSynonym(_) => "synonym",
        };
        let what = format!("the {what} of {}", change.name);
        match result {
            Ok(assignment) => self.progress.finish(id, assignment),
            Err(Failure::Rejected(message, assignment)) => {
                match self
                    .progress
                    .reject(id, assignment.map(|assignment| *assignment))
                {
                    Rejection::Held => {}
                    Rejection::AlreadyDone => {
                        self.status = Some(format!("WaniKani already had {what}."));
                    }
                    Rejection::Lost => {
                        self.error = Some(format!("WaniKani rejected {what}: {message}"));
                        // Stay open so that the message can be read.
                        self.should_quit = false;
                    }
                }
            }
            Err(failure) => {
                self.handle_failure(failure);
                return;
            }
        }
        self.is_outdated = true;
        self.save_progress();
    }

    fn handle_failure(&mut self, failure: Failure) {
        match failure {
            Failure::Connection => self.is_offline = true,
            Failure::Unauthorized => {
                self.is_token_rejected = true;
                self.error = Some(
                    "WaniKani rejected the token. Log out and sign in with a new one.".to_string(),
                );
            }
            Failure::Temporary(message) | Failure::Rejected(message, _) => {
                self.status = Some(message);
            }
        }
        self.retry_at = Some(Instant::now() + RECONNECT_DELAY);
    }

    fn handle_download(&mut self, download: Download) {
        self.is_offline = false;
        self.is_verified = true;
        let is_same = self.account_id() == Some(&download.account.id);
        if !is_same {
            // What was downloaded continues someone else's progress, so start over.
            self.switch_account(download.account);
            self.session += 1;
            self.is_syncing = false;
            self.screen = Screen::Menu;
            return;
        }
        self.progress.account = Some(download.account);
        self.progress.set_systems(download.systems);
        self.progress
            .merge(download.assignments, download.updated_at);
        self.progress
            .merge_statistics(download.statistics, download.statistics_updated_at);
        self.progress.merge_study_materials(
            download.study_materials,
            download.study_materials_updated_at,
        );
        self.save_progress();
    }

    fn account_id(&self) -> Option<&String> {
        Some(&self.progress.account.as_ref()?.id)
    }

    /// Uses another account's progress, and keeps that of the current one in a separate file.
    fn switch_account(&mut self, account: Account) {
        if self.account_id() == Some(&account.id) {
            self.progress.account = Some(account);
            self.save_progress();
            return;
        }
        let mut next = Progress::default();
        if let Some(path) = self.saver.as_ref().map(Saver::path) {
            if let Some(current) = self.account_id() {
                let current = account_path(path, current);
                let json = self.progress.json();
                if let Err(err) = progress::write(&current, &json) {
                    self.error = Some(format!("Could not store the progress: {err}"));
                }
            }
            match Progress::load(&account_path(path, &account.id)) {
                Ok((loaded, warning)) => {
                    next = loaded;
                    self.error = warning.or(self.error.take());
                }
                Err(err) => self.error = Some(format!("Could not read the progress: {err}")),
            }
        }
        self.progress = next;
        self.progress.account = Some(account);
        self.save_progress();
    }

    fn save_progress(&mut self) {
        if let Some(saver) = &self.saver {
            saver.save(self.progress.json());
        }
    }

    /// How many changes WaniKani has not got yet.
    fn unsent(&self) -> usize {
        self.progress.changes().len()
    }

    fn can_send(&self) -> bool {
        let has_to_wait = self.retry_at.is_some_and(|time| Instant::now() < time);
        self.client.is_some()
            && self.is_verified
            && !self.is_offline
            && !has_to_wait
            && !self.is_token_rejected
    }

    /// Whether changes are on their way, as opposed to waiting for something.
    fn is_sending(&self) -> bool {
        self.sending.is_some()
            || (self.can_send() && self.progress.next_change(Utc::now()).is_some())
    }

    /// Starts what there is to do in the background.
    fn work(&mut self) {
        let has_to_wait = self.retry_at.is_some_and(|time| Instant::now() < time);
        if self.client.is_none() || self.is_token_rejected || has_to_wait {
            return;
        }
        self.retry_at = None;
        self.send_next_change();

        let is_studying = matches!(
            self.screen,
            Screen::LessonStudy | Screen::LessonQuiz | Screen::ReviewQuiz | Screen::ExtraStudyQuiz
        );
        let is_due = self
            .synced_at
            .is_none_or(|time| time.elapsed() >= SYNC_INTERVAL);
        let is_idle = !is_studying && !self.is_sending();
        if self.is_offline || !self.is_verified || (is_idle && (is_due || self.is_outdated)) {
            self.start_sync();
        }
    }

    fn send_next_change(&mut self) {
        if self.sending.is_some() || !self.can_send() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let Some(change) = self.progress.next_change(Utc::now()).cloned() else {
            return;
        };
        let id = change.id;
        let job = Job {
            client,
            assignment_id: self.progress.assignment_id(change.subject_id),
            change,
        };
        match self.jobs.send(job) {
            Ok(()) => self.sending = Some(id),
            Err(_) => {
                self.error = Some("Sending stopped working. Restart the app.".to_string());
                self.retry_at = Some(Instant::now() + RECONNECT_DELAY);
            }
        }
    }

    /// Adds a change to the current subject, to be sent in the background.
    fn add_change(&mut self, kind: ChangeKind) {
        let Some(subject) = self.current_subject() else {
            return;
        };
        let (id, name) = (subject.id, subject.display_name());
        let system_id = subject.data.spaced_repetition_system_id;
        let change = self
            .progress
            .add(id, name.clone(), system_id, kind, Utc::now());
        if let Some(change) = change
            && change.from > 0
        {
            self.record_srs_change(change, &name);
        }
        self.save_progress();
        self.send_next_change();
    }

    fn start_sync(&mut self) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if self.is_syncing || self.should_quit {
            return;
        }
        self.is_syncing = true;
        self.is_outdated = false;
        let sync = background::Sync {
            session: self.session,
            client,
            database: self.database.clone(),
            database_path: self.database_path.clone(),
            updated_at: self.progress.assignments_updated_at(),
            statistics_updated_at: self.progress.statistics_updated_at.clone(),
            study_materials_updated_at: self.progress.study_materials_updated_at.clone(),
        };
        background::spawn_sync(sync, self.event_sender.clone());
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.force_quit = self.should_quit;
            self.should_quit = true;
            return;
        }
        if self.should_quit {
            return;
        }
        // Keys that cannot be typed into an answer work at any time.
        if self.press_button(key, false) {
            return;
        }
        if self.keys.is(Action::Debug, &key) {
            self.wants_debug = true;
            return;
        }

        match self.screen {
            Screen::Login => self.handle_login_key(key),
            Screen::Menu => self.handle_menu_key(key),
            Screen::Limit(mode) => self.handle_limit_key(key, mode),
            Screen::LessonStudy => self.handle_lesson_study_key(key),
            Screen::LessonQuiz => self.handle_lesson_quiz_key(key),
            Screen::ReviewQuiz => self.handle_review_quiz_key(key),
            Screen::ExtraStudy => self.handle_extra_study_key(key),
            Screen::ExtraStudyQuiz => self.handle_extra_study_quiz_key(key),
            Screen::Done(_) => self.handle_done_key(key),
        }
    }

    fn handle_login_key(&mut self, key: KeyEvent) {
        if self.keys.is(Action::Back, &key) {
            self.should_quit = true;
            return;
        }
        if self.keys.is(Action::Submit, &key) {
            self.login();
            return;
        }
        if self.keys.is(Action::Clear, &key) {
            self.token_input.clear();
            self.error = None;
            return;
        }
        match key.code {
            KeyCode::Backspace => {
                self.token_input.pop();
                self.error = None;
            }
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.token_input.push(character);
                self.error = None;
            }
            _ => {}
        }
    }

    fn handle_menu_key(&mut self, key: KeyEvent) {
        let is = |action| self.keys.is(action, &key);
        if is(Action::Quit) || is(Action::Back) {
            self.should_quit = true;
        } else if is(Action::Logout) && self.sending.is_some() {
            self.error = Some("Still sending. Try again in a moment.".to_string());
        } else if is(Action::Logout) {
            if let Err(err) = delete_stored_token() {
                self.error = Some(format!("Could not delete saved token: {err}"));
                return;
            }
            self.client = None;
            self.stored_token = None;
            self.session += 1;
            self.is_syncing = false;
            self.is_verified = false;
            self.token_input.clear();
            self.error = None;
            self.status = Some(match self.unsent() {
                0 => "Logged out. Saved token removed.".to_string(),
                count => {
                    format!("Logged out. {count} unsent changes are kept until you sign in again.")
                }
            });
            self.screen = Screen::Login;
        } else if is(Action::Reviews) {
            self.start_all_reviews();
        } else if is(Action::Lessons) {
            self.open_limit_prompt(SessionMode::Lessons);
        } else if is(Action::ExtraStudy) {
            self.error = None;
            self.status = None;
            self.screen = Screen::ExtraStudy;
        }
    }

    fn handle_extra_study_key(&mut self, key: KeyEvent) {
        if self.keys.is(Action::Back, &key) || self.keys.is(Action::Quit, &key) {
            self.error = None;
            self.screen = Screen::Menu;
            return;
        }
        let kind = ExtraStudy::ALL
            .into_iter()
            .find(|kind| self.keys.is(kind.action(), &key));
        if let Some(kind) = kind {
            self.start_extra_study(kind);
        }
    }

    fn handle_limit_key(&mut self, key: KeyEvent, mode: SessionMode) {
        if self.keys.is(Action::Back, &key) {
            self.error = None;
            self.screen = Screen::Menu;
            return;
        }
        if self.keys.is(Action::Submit, &key) {
            let available = self.available_count(mode);
            let limit = self.limit_input.parse().unwrap_or(available.min(10));
            self.start_session(mode, limit.clamp(1, available.max(1)));
            return;
        }
        match key.code {
            KeyCode::Backspace => {
                self.limit_input.pop();
            }
            KeyCode::Char(character) if character.is_ascii_digit() => {
                self.limit_input.push(character);
                self.error = None;
            }
            _ => {}
        }
    }

    fn handle_lesson_study_key(&mut self, key: KeyEvent) {
        let is = |action| self.keys.is(action, &key);
        if is(Action::Back) || is(Action::Quit) {
            self.screen = Screen::Menu;
        } else if is(Action::Next) {
            self.move_lesson_study(1);
        } else if is(Action::Previous) {
            self.move_lesson_study(-1);
        } else if is(Action::Quiz) {
            self.subject_index = 0;
            self.question = Question::Meaning;
            self.answer_input.clear();
            self.feedback = None;
            self.is_card_revealed = false;
            self.screen = Screen::LessonQuiz;
        } else {
            self.press_button(key, true);
        }
    }

    fn move_lesson_study(&mut self, delta: isize) {
        if self.subjects.is_empty() {
            return;
        }

        let last_index = self.subjects.len() - 1;
        let next_index = self
            .lesson_study_index
            .saturating_add_signed(delta)
            .min(last_index);

        if next_index != self.lesson_study_index {
            self.lesson_study_index = next_index;
            self.question = Question::Meaning;
            self.answer_input.clear();
            self.feedback = None;
            self.error = None;
            self.status = None;
        }
    }

    fn handle_lesson_quiz_key(&mut self, key: KeyEvent) {
        if self.anki {
            self.handle_card_key(key, SessionMode::Lessons);
            return;
        }
        if self.feedback.is_some() {
            if self.keys.is(Action::Continue, &key) {
                self.resolve_lesson_feedback();
            } else {
                self.handle_feedback_key(key);
            }
            return;
        }

        self.handle_answer_key(key, SessionMode::Lessons);
    }

    fn handle_review_quiz_key(&mut self, key: KeyEvent) {
        if self.anki {
            self.handle_card_key(key, SessionMode::Reviews);
            return;
        }
        if self.feedback.is_some() {
            if self.keys.is(Action::Continue, &key) {
                self.resolve_review_feedback();
            } else {
                self.handle_feedback_key(key);
            }
            return;
        }

        self.handle_answer_key(key, SessionMode::Reviews);
    }

    fn handle_extra_study_quiz_key(&mut self, key: KeyEvent) {
        if self.anki {
            self.handle_card_key(key, SessionMode::ExtraStudy);
            return;
        }
        if self.feedback.is_some() {
            if self.keys.is(Action::Continue, &key) {
                self.resolve_extra_study_feedback();
            } else {
                self.handle_feedback_key(key);
            }
            return;
        }

        self.handle_answer_key(key, SessionMode::ExtraStudy);
    }

    /// The keys for a wrong answer, other than going on.
    fn handle_feedback_key(&mut self, key: KeyEvent) {
        if self.keys.is(Action::Accept, &key) {
            self.accept_feedback_answer(false);
        } else if self.keys.is(Action::Synonym, &key) {
            self.accept_feedback_answer(true);
        } else if self.keys.is(Action::Later, &key) {
            self.ask_again_later();
        } else {
            self.press_button(key, true);
        }
    }

    /// One key shows the answer, then others say that it was not known, or that it was, like
    /// Anki's Again and Hard, Good or Easy.
    fn handle_card_key(&mut self, key: KeyEvent, mode: SessionMode) {
        let is = |action| self.keys.is(action, &key);
        if is(Action::Back) {
            self.is_card_revealed = false;
            self.screen = Screen::Menu;
        } else if !self.is_card_revealed && is(Action::AnkiShow) {
            self.error = None;
            self.status = None;
            self.is_card_revealed = true;
        } else if self.is_card_revealed && is(Action::AnkiAgain) {
            self.grade_card(false, mode);
        } else if self.is_card_revealed && is(Action::AnkiGood) {
            self.grade_card(true, mode);
        } else {
            self.press_button(key, true);
        }
    }

    fn handle_done_key(&mut self, key: KeyEvent) {
        if self.keys.is(Action::Quit, &key) || self.keys.is(Action::Back, &key) {
            self.should_quit = true;
        } else if self.keys.is(Action::Continue, &key) {
            self.screen = Screen::Menu;
        }
    }

    fn handle_answer_key(&mut self, key: KeyEvent, mode: SessionMode) {
        if self.keys.is(Action::Back, &key) {
            self.answer_hint = None;
            self.screen = Screen::Menu;
            return;
        }
        if self.keys.is(Action::Submit, &key) {
            self.grade_answer(mode);
            return;
        }
        match key.code {
            KeyCode::Backspace => {
                self.answer_hint = None;
                self.answer_input.pop();
            }
            KeyCode::Char(character) if self.question.allows(character) => {
                self.answer_hint = None;
                self.answer_input.push(character);
            }
            KeyCode::Char(_) => self.answer_hint = Some(self.question.script_hint().to_string()),
            _ => {}
        }
    }

    fn login(&mut self) {
        let token = self.token_input.trim().to_string();
        if token.is_empty() {
            self.error = Some("Enter a WaniKani API v2 token.".to_string());
            return;
        }

        self.sign_in(WaniKaniClient::new(token));
    }

    fn sign_in(&mut self, client: WaniKaniClient) {
        let is_known = self.stored_token.as_ref() == Some(&client.token)
            && self.progress.account.is_some()
            && self.progress.is_synced();
        if is_known {
            // The progress is here already, so there is no need to wait for a connection.
            self.status = None;
            self.error = None;
            self.is_verified = false;
            self.open_session(client);
            return;
        }

        match client.user() {
            Ok(account) => {
                self.error = None;
                self.switch_account(account);
                if let Err(err) = save_stored_token(&client.token) {
                    self.status = Some(format!("Signed in, but could not save token: {err}"));
                } else {
                    self.status = None;
                }
                self.stored_token = Some(client.token.clone());
                self.is_verified = true;
                self.open_session(client);
            }
            Err(err) => match Failure::new(err.as_ref()) {
                Failure::Connection => {
                    self.error = Some(
                        "Could not reach WaniKani. The first sign-in needs a connection."
                            .to_string(),
                    );
                }
                _ => {
                    self.error = Some(format!("Login failed: {err}"));
                    self.token_input.clear();
                }
            },
        }
    }

    fn open_session(&mut self, client: WaniKaniClient) {
        self.client = Some(client);
        self.session += 1;
        self.is_syncing = false;
        self.is_offline = false;
        self.is_token_rejected = false;
        self.retry_at = None;
        self.synced_at = None;
        self.screen = Screen::Menu;
        self.start_sync();
    }

    fn open_limit_prompt(&mut self, mode: SessionMode) {
        if !self.check_available(mode) {
            return;
        }

        self.error = None;
        self.status = None;
        self.limit_input = self.available_count(mode).min(10).to_string();
        self.screen = Screen::Limit(mode);
    }

    fn start_all_reviews(&mut self) {
        if self.check_available(SessionMode::Reviews) {
            self.start_session(SessionMode::Reviews, usize::MAX);
        }
    }

    fn check_available(&mut self, mode: SessionMode) -> bool {
        let is_available = self.available_count(mode) > 0;
        if !is_available {
            self.error = Some(format!(
                "No {} are available right now.",
                mode.label_lower()
            ));
        }
        is_available
    }

    fn start_session(&mut self, mode: SessionMode, limit: usize) {
        let mut ids = self.available(mode);
        if mode == SessionMode::Reviews {
            fastrand::shuffle(&mut ids);
        }
        ids.truncate(limit);
        self.start_session_with(mode, &ids);
    }

    fn start_extra_study(&mut self, kind: ExtraStudy) {
        let mut ids = self.extra_study(kind);
        if ids.is_empty() {
            self.error = Some(format!(
                "There are no {} to study.",
                kind.label().to_lowercase()
            ));
            return;
        }
        fastrand::shuffle(&mut ids);
        ids.truncate(EXTRA_STUDY_SIZE);
        self.start_session_with(SessionMode::ExtraStudy, &ids);
    }

    fn start_session_with(&mut self, mode: SessionMode, ids: &[u64]) {
        let Some(client) = self.client.as_ref() else {
            self.screen = Screen::Login;
            return;
        };

        match self.load_subjects(client, ids) {
            Ok(subjects) => {
                self.subjects = subjects;
                self.subject_index = 0;
                self.lesson_study_index = 0;
                self.question = Question::Meaning;
                self.answer_input.clear();
                self.feedback = None;
                self.is_card_revealed = false;
                self.incorrect_meaning_answers = 0;
                self.incorrect_reading_answers = 0;
                self.postponed.clear();
                self.correct_answers = 0;
                self.total_answers = 0;
                self.streak = 0;
                self.best_streak = 0;
                self.level_ups = 0;
                self.error = None;
                self.status = None;
                self.screen = match mode {
                    SessionMode::Lessons => Screen::LessonStudy,
                    SessionMode::Reviews => Screen::ReviewQuiz,
                    SessionMode::ExtraStudy => Screen::ExtraStudyQuiz,
                };
            }
            Err(err) => {
                self.error = Some(format!("Could not start {}: {err}", mode.label_lower()));
                if mode != SessionMode::ExtraStudy {
                    self.screen = Screen::Menu;
                }
            }
        }
    }

    /// Finds subjects in the local database, downloading any that are missing if possible.
    fn load_subjects(
        &self,
        client: &WaniKaniClient,
        ids: &[u64],
    ) -> AppResult<Vec<ApiResource<SubjectData>>> {
        let missing: Vec<u64> = ids
            .iter()
            .copied()
            .filter(|id| self.database.subject(*id).is_none())
            .collect();
        if self.database.is_empty() && self.is_syncing {
            return Err("the subjects are still loading. Try again in a moment".into());
        }
        let mut downloaded = HashMap::new();
        if !missing.is_empty() && !self.is_offline {
            match client.subjects(&missing) {
                Ok(subjects) => {
                    downloaded.extend(subjects.into_iter().map(|subject| (subject.id, subject)));
                }
                // Study the others.
                Err(_) if missing.len() < ids.len() => {}
                Err(err) => return Err(err),
            }
        }
        let subjects: Vec<_> = ids
            .iter()
            .filter_map(|id| {
                let stored = self.database.subject(*id).cloned();
                stored.or_else(|| downloaded.remove(id))
            })
            .collect();
        if subjects.is_empty() {
            return Err("the subjects are not downloaded yet".into());
        }
        Ok(subjects)
    }

    fn grade_answer(&mut self, mode: SessionMode) {
        let Some(subject) = self.current_subject() else {
            return;
        };

        let has_reading_question = subject.has_reading_question();
        let expected = match self.question {
            Question::Meaning => {
                let mut meanings = subject.accepted_meanings();
                meanings.extend(self.progress.meaning_synonyms(subject.id));
                meanings
            }
            Question::Reading => subject.accepted_readings(),
        };
        let typed = match self.question {
            Question::Meaning => self.answer_input.trim().to_string(),
            Question::Reading => to_hiragana(self.answer_input.trim()),
        };
        // Romaji that is not a kana, like "kq", is not an answer yet.
        let is_written = match self.question {
            Question::Meaning => typed.chars().all(is_meaning_character),
            Question::Reading => typed.chars().all(is_standard_kana),
        };
        if !is_written {
            self.answer_hint = Some(self.question.script_hint().to_string());
            return;
        }
        // Like on WaniKani, the other reading of a kanji is not a mistake.
        self.answer_hint = match self.question {
            Question::Meaning => None,
            Question::Reading => subject
                .other_reading_hint(&typed)
                .or_else(|| self.kanji_reading_hint(subject, &typed)),
        };
        if self.answer_hint.is_some() {
            return;
        }
        let grade = match self.question {
            Question::Meaning => grade_meaning_answer(&typed, &expected),
            Question::Reading => {
                if matches_answer(&typed, &expected) {
                    AnswerGrade::Correct
                } else {
                    AnswerGrade::Incorrect
                }
            }
        };
        let correct = grade.is_accepted();

        let previous_streak = self.streak;
        self.total_answers += 1;
        if correct {
            self.correct_answers += 1;
            self.set_streak(previous_streak + 1);
        } else {
            self.set_streak(0);
        }

        let action = match mode {
            SessionMode::Lessons => {
                if !correct {
                    FeedbackAction::ContinueQuestion
                } else if self.question == Question::Meaning && has_reading_question {
                    FeedbackAction::NextLessonQuestion
                } else {
                    FeedbackAction::NextLesson
                }
            }
            SessionMode::Reviews | SessionMode::ExtraStudy => {
                if self.question == Question::Meaning {
                    if !correct {
                        self.incorrect_meaning_answers += 1;
                    }
                    if has_reading_question {
                        FeedbackAction::NextReviewQuestion
                    } else {
                        FeedbackAction::SubmitReview
                    }
                } else {
                    if !correct {
                        self.incorrect_reading_answers += 1;
                    }
                    FeedbackAction::SubmitReview
                }
            }
        };

        self.feedback = Some(Feedback {
            shown_at: Instant::now(),
            previous_streak,
            correct,
            typo_accepted: grade == AnswerGrade::Typo,
            typed,
            expected,
            action,
            question: self.question,
            is_saved: false,
        });
        // A wrong answer can still be accepted, and a saved review cannot be changed.
        if correct {
            self.save_result();
        }
    }

    /// Grades the flashcard that is shown, which asks for the meaning and reading at once.
    ///
    /// In reviews an unknown card counts as a wrong meaning and reading, which WaniKani's SRS
    /// treats like a single mistake. Lessons and extra study show it again at the end.
    fn grade_card(&mut self, knew: bool, mode: SessionMode) {
        let Some(subject) = self.current_subject() else {
            return;
        };
        let has_reading_question = subject.has_reading_question();
        self.is_card_revealed = false;
        self.total_answers += 1;
        if knew {
            self.correct_answers += 1;
            self.set_streak(self.streak + 1);
        } else {
            self.set_streak(0);
        }

        match mode {
            SessionMode::Lessons | SessionMode::ExtraStudy if !knew => {
                self.postpone_current(Question::Meaning);
                return;
            }
            SessionMode::Lessons => self.start_current_assignment(),
            SessionMode::Reviews => {
                if !knew {
                    self.incorrect_meaning_answers += 1;
                    if has_reading_question {
                        self.incorrect_reading_answers += 1;
                    }
                }
                self.submit_current_review();
            }
            SessionMode::ExtraStudy => {}
        }
        self.subject_index += 1;
        self.start_item();
        if self.subject_index >= self.subjects.len() {
            self.screen = Screen::Done(mode);
        }
    }

    /// Saves the current subject's result if it is complete and has not been saved yet.
    fn save_result(&mut self) {
        // Extra study is only practice.
        if self.screen == Screen::ExtraStudyQuiz {
            return;
        }
        let Some(feedback) = self.feedback.as_mut() else {
            return;
        };
        let action = feedback.action;
        if std::mem::replace(&mut feedback.is_saved, true) {
            return;
        }
        match action {
            FeedbackAction::NextLesson => self.start_current_assignment(),
            FeedbackAction::SubmitReview => self.submit_current_review(),
            _ => {}
        }
    }

    fn set_streak(&mut self, streak: usize) {
        self.streak = streak;
        self.best_streak = self.best_streak.max(streak);
    }

    fn resolve_lesson_feedback(&mut self) {
        self.save_result();
        let Some(feedback) = self.feedback.take() else {
            return;
        };

        self.answer_input.clear();
        match feedback.action {
            FeedbackAction::ContinueQuestion => {}
            FeedbackAction::NextLessonQuestion => self.question = Question::Reading,
            FeedbackAction::NextLesson => {
                self.subject_index += 1;
                self.start_item();
                if self.subject_index >= self.subjects.len() {
                    self.screen = Screen::Done(SessionMode::Lessons);
                } else {
                    self.screen = Screen::LessonQuiz;
                }
            }
            _ => {}
        }
    }

    fn resolve_review_feedback(&mut self) {
        self.save_result();
        let Some(feedback) = self.feedback.take() else {
            return;
        };

        self.answer_input.clear();
        match feedback.action {
            FeedbackAction::NextReviewQuestion => self.question = Question::Reading,
            FeedbackAction::SubmitReview => {
                self.subject_index += 1;
                self.start_item();
                if self.subject_index >= self.subjects.len() {
                    self.screen = Screen::Done(SessionMode::Reviews);
                }
            }
            _ => {}
        }
    }

    /// Moves on like in reviews, except that a wrong answer asks the item again later.
    fn resolve_extra_study_feedback(&mut self) {
        let Some(feedback) = self.feedback.take() else {
            return;
        };

        self.answer_input.clear();
        if !feedback.correct {
            self.postpone_current(feedback.question);
            return;
        }
        match feedback.action {
            FeedbackAction::NextReviewQuestion => self.question = Question::Reading,
            FeedbackAction::SubmitReview => {
                self.subject_index += 1;
                self.start_item();
                if self.subject_index >= self.subjects.len() {
                    self.screen = Screen::Done(SessionMode::ExtraStudy);
                }
            }
            _ => {}
        }
    }

    /// Sets up the current item's questions, from where they were left if it was postponed.
    fn start_item(&mut self) {
        let id = self.current_subject().map(|subject| subject.id);
        let postponed = id.and_then(|id| self.postponed.remove(&id));
        let item = postponed.unwrap_or(Postponed {
            question: Question::Meaning,
            incorrect_meaning_answers: 0,
            incorrect_reading_answers: 0,
        });
        self.question = item.question;
        self.incorrect_meaning_answers = item.incorrect_meaning_answers;
        self.incorrect_reading_answers = item.incorrect_reading_answers;
    }

    /// Discards a wrong answer and moves its item to the end of the session.
    fn ask_again_later(&mut self) {
        let Some(feedback) = self.feedback.take_if(|feedback| !feedback.correct) else {
            return;
        };

        self.total_answers = self.total_answers.saturating_sub(1);
        self.set_streak(feedback.previous_streak);
        if self.screen == Screen::ReviewQuiz {
            self.forget_incorrect_answer(feedback.question);
        }
        self.answer_input.clear();
        self.postpone_current(feedback.question);
    }

    /// Moves the current item to the end of the session, to continue with `question`.
    fn postpone_current(&mut self, question: Question) {
        if self.subject_index < self.subjects.len() {
            let subject = self.subjects.remove(self.subject_index);
            let item = Postponed {
                question,
                incorrect_meaning_answers: self.incorrect_meaning_answers,
                incorrect_reading_answers: self.incorrect_reading_answers,
            };
            self.postponed.insert(subject.id, item);
            self.subjects.push(subject);
        }
        self.start_item();
    }

    fn forget_incorrect_answer(&mut self, question: Question) {
        let incorrect_answers = match question {
            Question::Meaning => &mut self.incorrect_meaning_answers,
            Question::Reading => &mut self.incorrect_reading_answers,
        };
        *incorrect_answers = incorrect_answers.saturating_sub(1);
    }

    fn accept_feedback_answer(&mut self, add_synonym: bool) {
        let Some(feedback) = self.feedback.as_ref() else {
            return;
        };

        let question = feedback.question;
        let is_synonym_allowed = question == Question::Meaning;
        if feedback.correct
            || (add_synonym && !is_synonym_allowed)
            || feedback.typed.trim().is_empty()
        {
            return;
        }
        let typed = feedback.typed.trim().to_string();
        let streak = feedback.previous_streak + 1;

        if add_synonym {
            self.add_current_meaning_synonym(typed);
            self.status = Some("Synonym added and answer accepted.".to_string());
        } else {
            self.status = Some("Answer accepted for this session.".to_string());
        }

        self.correct_answers += 1;
        self.set_streak(streak);
        if self.screen == Screen::ReviewQuiz {
            self.forget_incorrect_answer(question);
        }

        let action = self.accepted_action(question);
        if let Some(feedback) = self.feedback.as_mut() {
            feedback.correct = true;
            feedback.typo_accepted = false;
            feedback.action = action;
        }

        match self.screen {
            Screen::LessonQuiz => self.resolve_lesson_feedback(),
            Screen::ReviewQuiz => self.resolve_review_feedback(),
            Screen::ExtraStudyQuiz => self.resolve_extra_study_feedback(),
            _ => {}
        }
    }

    fn accepted_action(&self, question: Question) -> FeedbackAction {
        let has_reading_question = question == Question::Meaning
            && self
                .current_subject()
                .is_some_and(ApiResource::has_reading_question);

        match self.screen {
            Screen::LessonQuiz => {
                if has_reading_question {
                    FeedbackAction::NextLessonQuestion
                } else {
                    FeedbackAction::NextLesson
                }
            }
            Screen::ReviewQuiz | Screen::ExtraStudyQuiz => {
                if has_reading_question {
                    FeedbackAction::NextReviewQuestion
                } else {
                    FeedbackAction::SubmitReview
                }
            }
            _ => FeedbackAction::ContinueQuestion,
        }
    }

    fn add_current_meaning_synonym(&mut self, synonym: String) {
        self.add_change(ChangeKind::AddSynonym(synonym));
    }

    fn start_current_assignment(&mut self) {
        self.add_change(ChangeKind::StartLesson);
    }

    fn submit_current_review(&mut self) {
        self.add_change(ChangeKind::Review {
            incorrect_meaning_answers: self.incorrect_meaning_answers,
            incorrect_reading_answers: self.incorrect_reading_answers,
        });
    }

    fn record_srs_change(&mut self, change: SrsChange, display_name: &str) {
        if change.is_level_up() {
            self.level_ups += 1;
            self.notification = Some(change.notification(display_name));
        }
    }

    /// A hint asking for the vocabulary reading when `typed` is a reading of the kanji that the
    /// vocabulary is written with, such as そく for 足 (あし).
    fn kanji_reading_hint(
        &self,
        subject: &ApiResource<SubjectData>,
        typed: &str,
    ) -> Option<String> {
        if subject.object != "vocabulary" || matches_answer(typed, &subject.accepted_readings()) {
            return None;
        }
        let kanji = self.database.kanji(subject.characters()?)?;
        let normalized = normalize_answer(typed);
        let reading = kanji
            .data
            .readings
            .iter()
            .find(|reading| normalize_answer(&reading.reading) == normalized)?;
        Some(match reading.kind.as_deref().map(reading_kind_label) {
            Some(kind) => {
                format!("That is the kanji's {kind}. Type the vocabulary reading instead.")
            }
            None => "That is the kanji's reading. Type the vocabulary reading instead.".to_string(),
        })
    }

    /// Runs the command of the button for `key`, if there is one, with the subject that is shown.
    /// Keys that would be typed into an answer are only handled if `is_typing_free`.
    fn press_button(&mut self, key: KeyEvent, is_typing_free: bool) -> bool {
        let button = self
            .buttons
            .iter()
            .find(|button| button.key.matches(&key) && button.key.is_typed() == is_typing_free);
        let Some(button) = button else {
            return false;
        };
        let subject = match self.screen {
            Screen::LessonStudy => self.subjects.get(self.lesson_study_index),
            Screen::LessonQuiz | Screen::ReviewQuiz | Screen::ExtraStudyQuiz => {
                self.current_subject()
            }
            _ => None,
        };
        let Some(subject) = subject else {
            return false;
        };
        let word = subject
            .characters()
            .unwrap_or(&subject.data.slug)
            .to_string();
        match config::run(button, &word, self.event_sender.clone()) {
            Ok(()) => {
                self.error = None;
                self.status = Some(format!("{}: ran with {word}.", button.key));
            }
            Err(err) => self.error = Some(format!("{} could not run sh: {err}", button.key)),
        }
        true
    }

    fn current_subject(&self) -> Option<&ApiResource<SubjectData>> {
        self.subjects.get(self.subject_index)
    }

    fn available(&self, mode: SessionMode) -> Vec<u64> {
        match mode {
            SessionMode::Lessons => self.progress.lessons(&self.database, Utc::now()),
            SessionMode::Reviews => self.progress.reviews(&self.database, Utc::now()),
            SessionMode::ExtraStudy => Vec::new(),
        }
    }

    fn extra_study(&self, kind: ExtraStudy) -> Vec<u64> {
        let now = Utc::now();
        match kind {
            ExtraStudy::RecentLessons => {
                let since = now - RECENT_LESSONS;
                self.progress.recent_lessons(&self.database, since, now)
            }
            ExtraStudy::RecentMistakes => self.progress.study_history().mistakes(now),
            ExtraStudy::Burned => self.progress.burned(&self.database, now),
        }
    }

    fn available_count(&self, mode: SessionMode) -> usize {
        self.available(mode).len()
    }

    fn render_login(&self, frame: &mut Frame) {
        let area = centered_rect(72, 17, frame.area());
        frame.render_widget(Clear, area);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(4),
                Constraint::Length(4),
                Constraint::Length(6),
            ])
            .split(area);

        let title = Paragraph::new("WaniKani Login")
            .alignment(Alignment::Center)
            .block(Block::default().borders(Borders::ALL));
        frame.render_widget(title, chunks[0]);

        let help = Paragraph::new(
            "Paste an API v2 token with permissions for user info, subjects, assignments, study materials, starting assignments, and creating reviews. A successful login is saved until you log out.",
        )
        .wrap()
        .block(Block::default().borders(Borders::LEFT | Borders::RIGHT));
        frame.render_widget(help, chunks[1]);

        let masked = "*".repeat(self.token_input.chars().count());
        let input = Paragraph::new(vec![
            Line::from(masked),
            Line::styled(
                format!("{} characters", self.token_input.trim().chars().count()),
                Style::default().fg(Color::Gray),
            ),
        ])
        .style(Style::default().fg(Color::Yellow))
        .block(Block::default().title("API token").borders(Borders::ALL));
        frame.render_widget(input, chunks[2]);

        self.render_status_panel(
            frame,
            chunks[3],
            &format!(
                "{} signs in. {} clears the field. {} quits.",
                self.keys.all(Action::Submit),
                self.keys.all(Action::Clear),
                self.keys.all(Action::Back)
            ),
        );
    }

    fn render_menu(&self, frame: &mut Frame) {
        let outer = frame.area();
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .margin(1)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(6),
                Constraint::Min(0),
                Constraint::Length(3),
            ])
            .split(outer);

        let account = self.progress.account.as_ref();
        let username = account.map_or("", |account| account.username.as_str());
        let header = Paragraph::new(Line::from(vec![
            Span::styled(
                "WaniKani TUI",
                Style::default().add_modifier(Modifier::Bold),
            ),
            Span::raw("  "),
            Span::styled(username, Style::default().fg(Color::Cyan)),
            Span::styled(self.connection_label(), Style::default().fg(Color::Yellow)),
        ]))
        .block(
            Block::default()
                .title_bottom(format!(
                    " {}: reviews  {}: lessons  {}: extra study  {}: log out  {}: quit ",
                    self.keys.first(Action::Reviews),
                    self.keys.first(Action::Lessons),
                    self.keys.first(Action::ExtraStudy),
                    self.keys.first(Action::Logout),
                    self.keys.first(Action::Quit)
                ))
                .borders(Borders::ALL),
        );
        frame.render_widget(header, chunks[0]);

        let cards = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(chunks[1]);

        let lessons = stat_card(
            "Lessons",
            self.available_count(SessionMode::Lessons),
            &format!("Press {}", self.keys.first(Action::Lessons)),
            Color::Green,
        );
        frame.render_widget(lessons, cards[0]);

        let reviews = stat_card(
            "Reviews",
            self.available_count(SessionMode::Reviews),
            &format!("Press {}", self.keys.first(Action::Reviews)),
            Color::Magenta,
        );
        frame.render_widget(reviews, cards[1]);

        self.dashboard().render(frame, chunks[2]);

        let fallback = if self.is_offline {
            "Offline. Progress is kept here and sent when there is a connection."
        } else if self.is_sending() {
            "Sending..."
        } else if self.is_syncing && !self.progress.is_synced() {
            "Downloading your progress..."
        } else if self.is_syncing {
            "Updating..."
        } else {
            "Ready."
        };
        self.render_status_panel(frame, chunks[3], fallback);
    }

    fn dashboard(&self) -> Dashboard {
        let now = Local::now();
        let utc = now.with_timezone(&Utc);
        let upcoming = self.progress.upcoming_reviews(&self.database, utc);
        let history = self.progress.study_history();
        let mistakes = history.mistakes(utc).into_iter();
        let mistakes = mistakes
            .filter_map(|id| self.database.subject(id))
            .map(|subject| Mistake {
                name: subject.display_name(),
                color: subject.kind_color(),
            });
        Dashboard {
            today: now.date_naive(),
            reviews: self.available_count(SessionMode::Reviews),
            forecast: Forecast::new(&upcoming, now),
            mistakes: mistakes.collect(),
            history,
        }
    }

    /// Whether there is no connection, and how many changes are waiting for one.
    fn connection_label(&self) -> String {
        let mut label = String::new();
        if self.is_offline {
            label.push_str("  Offline");
        }
        if self.unsent() > 0 {
            label.push_str(&format!("  {} unsent", self.unsent()));
        }
        label
    }

    fn render_limit(&self, frame: &mut Frame, mode: SessionMode) {
        let area = centered_rect(60, 10, frame.area());
        frame.render_widget(Clear, area);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Min(1),
            ])
            .split(area);

        let title = Paragraph::new(format!("Start {}", mode.label_title()))
            .alignment(Alignment::Center)
            .block(Block::default().borders(Borders::ALL));
        frame.render_widget(title, chunks[0]);

        let available = Paragraph::new(format!("Available: {}", self.available_count(mode)))
            .block(Block::default().borders(Borders::LEFT | Borders::RIGHT));
        frame.render_widget(available, chunks[1]);

        let input = Paragraph::new(self.limit_input.as_str())
            .style(Style::default().fg(Color::Yellow))
            .block(Block::default().title("Session size").borders(Borders::ALL));
        frame.render_widget(input, chunks[2]);

        let hint = format!(
            "{} starts. {} returns to menu.",
            self.keys.all(Action::Submit),
            self.keys.all(Action::Back)
        );
        self.render_status_panel(frame, chunks[3], &hint);
    }

    fn render_extra_study(&self, frame: &mut Frame) {
        let area = centered_rect(60, 14, frame.area());
        frame.render_widget(Clear, area);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(7),
                Constraint::Min(1),
            ])
            .split(area);

        let title = Paragraph::new("Extra Study")
            .alignment(Alignment::Center)
            .block(Block::default().borders(Borders::ALL));
        frame.render_widget(title, chunks[0]);

        let mut lines = vec![
            Line::styled(
                "Practice without changing your SRS stages.",
                Style::default().fg(Color::Gray),
            ),
            Line::default(),
        ];
        for kind in ExtraStudy::ALL {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{}  ", self.keys.all(kind.action())),
                    Style::default().fg(Color::Cyan),
                ),
                Span::styled(
                    format!("{:<16}", kind.label()),
                    Style::default().add_modifier(Modifier::Bold),
                ),
                Span::styled(
                    format!("{:>5}", self.extra_study(kind).len()),
                    Style::default().fg(Color::Yellow),
                ),
                Span::styled(
                    format!("  {}", kind.description()),
                    Style::default().fg(Color::Gray),
                ),
            ]));
        }
        let choices = Paragraph::new(lines)
            .block(Block::default().borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM));
        frame.render_widget(choices, chunks[1]);

        let fallback = format!(
            "Each starts up to {EXTRA_STUDY_SIZE} items. {} returns to menu.",
            self.keys.all(Action::Back)
        );
        self.render_status_panel(frame, chunks[2], &fallback);
    }

    fn render_lesson_study(&self, frame: &mut Frame) {
        let Some(subject) = self.subjects.get(self.lesson_study_index) else {
            return;
        };

        // Mnemonics can be long, so the subject takes at most half of the space.
        let outer = frame.area();
        let max_header = outer.height / 2;
        let (header, header_height) = self.subject_header_at(
            subject,
            SessionMode::Lessons,
            self.lesson_study_index,
            outer.width.saturating_sub(2),
            max_header,
        );
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .horizontal_margin(1)
            .constraints([
                Constraint::Length(header_height),
                Constraint::Min(0),
                Constraint::Length(STATUS_HEIGHT),
            ])
            .split(outer);

        frame.render_widget(header, chunks[0]);

        let mut lines = vec![
            Line::from(vec![
                Span::styled("Meanings: ", Style::default().add_modifier(Modifier::Bold)),
                Span::raw(subject.accepted_meanings().join(", ")),
            ]),
            Line::from(vec![
                Span::styled("Readings: ", Style::default().add_modifier(Modifier::Bold)),
                Span::raw(optional_join(subject.accepted_readings())),
            ]),
            Line::from(""),
        ];

        if let Some(mnemonic) = subject.data.meaning_mnemonic.as_deref() {
            lines.push(Line::styled(
                "Meaning mnemonic",
                Style::default().add_modifier(Modifier::Bold),
            ));
            lines.push(Line::from(strip_html(mnemonic)));
            lines.push(Line::from(""));
        }
        if let Some(mnemonic) = subject.data.reading_mnemonic.as_deref() {
            lines.push(Line::styled(
                "Reading mnemonic",
                Style::default().add_modifier(Modifier::Bold),
            ));
            lines.push(Line::from(strip_html(mnemonic)));
        }

        let body = Paragraph::new(lines)
            .wrap()
            .block(Block::default().title("Lesson").borders(Borders::ALL));
        frame.render_widget(body, chunks[1]);

        self.render_status_panel(
            frame,
            chunks[2],
            &format!(
                "{} previous. {} next. {} starts the quiz. {} returns to menu.",
                self.keys.all(Action::Previous),
                self.keys.all(Action::Next),
                self.keys.all(Action::Quiz),
                self.keys.all(Action::Back)
            ),
        );
    }

    fn render_quiz(&self, frame: &mut Frame, mode: SessionMode) {
        let Some(subject) = self.current_subject() else {
            return;
        };

        let outer = frame.area();
        let max_header = outer
            .height
            .saturating_sub(QUIZ_PANELS_HEIGHT + STATUS_HEIGHT);
        let (header, header_height) = self.subject_header_at(
            subject,
            mode,
            self.subject_index,
            outer.width.saturating_sub(2),
            max_header,
        );
        // The subject and the answer are in the middle of the screen. What comes after an answer
        // takes the room below, and the room above if it needs more.
        let width = outer.width.saturating_sub(2);
        let free = outer
            .height
            .saturating_sub(header_height + QUIZ_PANELS_HEIGHT + STATUS_HEIGHT);
        let below = outer.height.saturating_sub(header_height + STATUS_HEIGHT);
        let space = (free / 2).min(below.saturating_sub(self.quiz_body_height(subject, width)));
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .horizontal_margin(1)
            .constraints([
                Constraint::Length(space),
                Constraint::Length(header_height),
                Constraint::Min(0),
                Constraint::Length(STATUS_HEIGHT),
            ])
            .split(outer);
        let chunks = &chunks[1..];

        frame.render_widget(header, chunks[0]);
        let mut hint = format!(
            "{} returns to menu. Ctrl+C quits.",
            self.keys.all(Action::Back)
        );
        if self.is_offline {
            hint.push_str(&self.connection_label());
        }
        if self.anki {
            self.render_card(frame, subject, chunks[1]);
            self.render_status_panel(frame, chunks[2], &hint);
            return;
        }
        let Some(feedback) = self.feedback.as_ref() else {
            self.render_question(frame, chunks[1]);
            self.render_status_panel(frame, chunks[2], &hint);
            return;
        };

        // The feedback replaces the hint if it needs the room, but not a message.
        let needed = feedback_height(feedback, chunks[1].width);
        let has_message = self.error.is_some() || self.status.is_some();
        let shows_status = has_message || needed <= chunks[1].height;
        let bottom = if shows_status {
            chunks[1].bottom()
        } else {
            chunks[2].bottom()
        };
        let top = chunks[1].y.min(bottom.saturating_sub(needed));
        let area = Rect {
            y: top,
            height: bottom - top,
            ..chunks[1]
        };
        frame.render_widget(Clear, area);
        render_feedback(frame, area, feedback, self.streak, &self.keys);
        if shows_status {
            self.render_status_panel(frame, chunks[2], &hint);
        }
    }

    /// The rows that the panel below the subject needs, at `width` columns.
    fn quiz_body_height(&self, subject: &ApiResource<SubjectData>, width: u16) -> u16 {
        let needed = if self.anki && self.is_card_revealed {
            let inner_width = usize::from(width.saturating_sub(2)).max(1);
            let rows: usize = self
                .card_lines(subject)
                .iter()
                .map(|line| wrapped_rows(line, inner_width))
                .sum();
            rows as u16 + 2
        } else if let Some(feedback) = self.feedback.as_ref().filter(|_| !self.anki) {
            feedback_height(feedback, width)
        } else {
            0
        };
        needed.max(QUIZ_PANELS_HEIGHT)
    }

    fn render_question(&self, frame: &mut Frame, area: Rect) {
        let (title, answer) = match self.question {
            Question::Meaning => ("Meaning", self.answer_input.clone()),
            Question::Reading => ("Reading", to_hiragana(&self.answer_input)),
        };
        let area = Rect {
            height: ANSWER_HEIGHT.min(area.height),
            ..area
        };
        let mut block = Block::default().title(title).borders(Borders::ALL);
        if let Some(hint) = self.answer_hint.as_deref() {
            block = block.title_bottom(
                Line::from(format!(" {hint} ")).style(Style::default().fg(Color::LightMagenta)),
            );
        }
        let input = Paragraph::new(answer)
            .style(Style::default().fg(Color::Yellow))
            .block(block);
        frame.render_widget(input, area);
    }

    /// The back of the flashcard once it is revealed, and how to reveal it before that.
    fn render_card(&self, frame: &mut Frame, subject: &ApiResource<SubjectData>, area: Rect) {
        if !self.is_card_revealed {
            let area = Rect {
                height: ANSWER_HEIGHT.min(area.height),
                ..area
            };
            let prompt = Paragraph::new("Recall the meaning and reading.")
                .alignment(Alignment::Center)
                .block(
                    Block::default()
                        .title("Card")
                        .title_bottom(format!(
                            " {}: show answer ",
                            self.keys.first(Action::AnkiShow)
                        ))
                        .borders(Borders::ALL),
                );
            frame.render_widget(prompt, area);
            return;
        }

        let lines = self.card_lines(subject);
        // Like feedback, the answer covers part of the subject if it needs the room.
        let inner_width = usize::from(area.width.saturating_sub(2)).max(1);
        let rows: usize = lines
            .iter()
            .map(|line| wrapped_rows(line, inner_width))
            .sum();
        let bottom = area.bottom();
        let top = area.y.min(bottom.saturating_sub(rows as u16 + 2));
        let area = Rect {
            y: top,
            height: bottom - top,
            ..area
        };
        frame.render_widget(Clear, area);
        let answer = Paragraph::new(lines)
            .wrap()
            .alignment(Alignment::Center)
            .block(
                Block::default()
                    .title("Answer")
                    .title_bottom(format!(
                        " {}: again  {}: good ",
                        self.keys.first(Action::AnkiAgain),
                        self.keys.first(Action::AnkiGood)
                    ))
                    .borders(Borders::ALL),
            );
        frame.render_widget(answer, area);
    }

    /// The back of the flashcard: the answers, and the characters as text.
    fn card_lines(&self, subject: &ApiResource<SubjectData>) -> Vec<Line> {
        let mut meanings = subject.accepted_meanings();
        meanings.extend(self.progress.meaning_synonyms(subject.id));
        let mut lines = vec![Line::from(vec![
            Span::styled("Meaning: ", Style::default().add_modifier(Modifier::Bold)),
            Span::raw(meanings.join(", ")),
        ])];
        if subject.has_reading_question() {
            lines.push(Line::from(vec![
                Span::styled("Reading: ", Style::default().add_modifier(Modifier::Bold)),
                Span::raw(subject.accepted_readings().join(", ")),
            ]));
        }
        // The pixel art cannot be copied, so the characters are written as text as well.
        if let Some(characters) = subject.characters() {
            lines.push(Line::default());
            lines.push(Line::styled(
                characters,
                Style::default().add_modifier(Modifier::Bold),
            ));
        }
        lines
    }

    fn render_done(&self, frame: &mut Frame, mode: SessionMode) {
        let area = centered_rect(70, 12, frame.area());
        frame.render_widget(Clear, area);
        let title = format!("{} complete", mode.label_title());
        let mut lines = vec![
            Line::styled(title, Style::default().add_modifier(Modifier::Bold)),
            Line::from(""),
            Line::from(format!(
                "Answers: {}/{} correct ({}%)",
                self.correct_answers,
                self.total_answers,
                self.correct_answers * 100 / self.total_answers.max(1)
            )),
            Line::styled(
                format!("Best combo: x{}", self.best_streak),
                Style::default().fg(effects::streak_color(self.best_streak)),
            ),
        ];
        if self.level_ups > 0 {
            lines.push(Line::styled(
                format!("Leveled up: {}", self.level_ups),
                Style::default().fg(Color::Green),
            ));
        }
        if let Some(status) = self.status.as_ref() {
            lines.push(Line::from(""));
            lines.push(Line::from(status.as_str()));
        }
        lines.push(Line::from(""));
        lines.push(Line::from(format!(
            "{} returns to menu. {} quits.",
            self.keys.all(Action::Continue),
            self.keys.all(Action::Quit)
        )));

        let panel = Paragraph::new(lines)
            .alignment(Alignment::Center)
            .block(Block::default().borders(Borders::ALL));
        frame.render_widget(panel, area);
    }

    /// Builds the panel showing the subject, and the height it needs including borders.
    ///
    /// The subject is drawn as pixel art if that fits in `width` by `max_height`.
    fn subject_header_at(
        &self,
        subject: &ApiResource<SubjectData>,
        mode: SessionMode,
        index: usize,
        width: u16,
        max_height: u16,
    ) -> (Paragraph, u16) {
        let progress = format!(
            " {} {}/{} ",
            mode.singular_title(),
            index + 1,
            self.subjects.len()
        );
        let mut title = Line::from(vec![
            Span::styled(progress, Style::default().fg(Color::Cyan)),
            Span::styled(
                format!("{} ", subject.kind_label()),
                Style::default().fg(Color::Yellow),
            ),
        ]);
        if self.screen != Screen::LessonStudy && self.streak >= 2 {
            title.push_span(Span::styled(
                format!("─ Combo x{} ", self.streak),
                Style::default()
                    .fg(effects::streak_color(self.streak))
                    .add_modifier(Modifier::Bold),
            ));
        }
        let bar_width = f64::from(width) * self.progress();
        let progress_bar = Line::styled(
            "━".repeat(bar_width as usize),
            Style::default().fg(Color::Green),
        );

        let is_radical = subject.object == "radical";
        let text = match subject.characters() {
            Some(characters) => Some(characters.to_string()),
            None if is_radical => pixel::radical(&subject.data.slug),
            None => None,
        };
        let pixel_art = text.and_then(|text| {
            let drawn =
                pixel::render_lines(&text, width.into(), max_height.saturating_sub(2).into());
            drawn.map(|drawn| (text, drawn))
        });
        let mut picture = None;
        let mut lines: Vec<Line> = match pixel_art {
            // The picture takes as much room as the pixel art, which it is drawn in place of.
            Some((text, (lines, count))) if self.has_pictures => {
                picture = Some((text, count, lines.len() as u16));
                vec![Line::default(); lines.len()]
            }
            Some((_, (lines, _))) => lines,
            None => vec![Line::styled(
                subject.display_name(),
                Style::default().add_modifier(Modifier::Bold),
            )],
        };

        // Keep the strokes off the edges of the background if there is room.
        if lines.len() as u16 + 4 <= max_height {
            lines.insert(0, Line::default());
            lines.push(Line::default());
        }

        let is_flashing = self
            .celebration_elapsed()
            .is_some_and(|elapsed| elapsed < effects::FLASH);
        let background = if is_flashing {
            effects::FLASH_COLOR
        } else {
            subject.kind_color()
        };

        let height = lines.len() as u16 + 2;
        let mut header = Paragraph::new(lines)
            .alignment(Alignment::Center)
            .style(Style::default().fg(SUBJECT_INK).bg(background))
            .block(
                Block::default()
                    .title(title)
                    .title_bottom(progress_bar)
                    .borders(Borders::TOP | Borders::BOTTOM)
                    .plain_border(),
            );
        if let Some((text, lines, rows)) = picture {
            header = header.picture(Picture {
                text,
                lines,
                rows,
                ink: SUBJECT_INK,
                background,
            });
        }
        (header, height)
    }

    /// How much of the session is done, from 0 to 1.
    fn progress(&self) -> f64 {
        let total = self.subjects.len().max(1) as f64;
        if self.screen == Screen::LessonStudy {
            return (self.lesson_study_index + 1) as f64 / total;
        }

        let current = match self.feedback.as_ref().map(|feedback| feedback.action) {
            Some(FeedbackAction::NextLesson | FeedbackAction::SubmitReview) => 1.0,
            Some(FeedbackAction::NextLessonQuestion | FeedbackAction::NextReviewQuestion) => 0.5,
            Some(FeedbackAction::ContinueQuestion) | None => match self.question {
                Question::Meaning => 0.0,
                Question::Reading => 0.5,
            },
        };
        (self.subject_index as f64 + current) / total
    }

    fn render_status_panel(&self, frame: &mut Frame, area: Rect, fallback: &str) {
        let message = self
            .error
            .as_deref()
            .or(self.status.as_deref())
            .unwrap_or(fallback);
        let color = if self.error.is_some() {
            Color::Red
        } else {
            Color::Gray
        };
        let borders = if area.height < 3 {
            Borders::NONE
        } else {
            Borders::ALL
        };
        let status = Paragraph::new(message)
            .style(Style::default().fg(color))
            .wrap()
            .block(Block::default().borders(borders));
        frame.render_widget(status, area);
    }
}

impl SessionMode {
    fn label_lower(self) -> &'static str {
        match self {
            SessionMode::Lessons => "lessons",
            SessionMode::Reviews => "reviews",
            SessionMode::ExtraStudy => "extra study",
        }
    }

    fn label_title(self) -> &'static str {
        match self {
            SessionMode::Lessons => "Lessons",
            SessionMode::Reviews => "Reviews",
            SessionMode::ExtraStudy => "Extra study",
        }
    }

    fn singular_title(self) -> &'static str {
        match self {
            SessionMode::Lessons => "Lesson",
            SessionMode::Reviews => "Review",
            SessionMode::ExtraStudy => "Extra study",
        }
    }
}

#[derive(Clone)]
struct WaniKaniClient {
    token: String,
    base: String,
    agent: ureq::Agent,
}

impl WaniKaniClient {
    fn new(token: String) -> Self {
        Self::with_base(token, API_BASE.to_string())
    }

    fn with_base(token: String, base: String) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(30))
            .timeout_write(Duration::from_secs(30))
            .build();
        Self { token, base, agent }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.base)
    }

    fn updated_subjects(
        &self,
        updated_after: Option<&str>,
    ) -> AppResult<(Vec<ApiResource<SubjectData>>, Option<String>)> {
        self.updated("subjects", updated_after)
    }

    fn updated_assignments(
        &self,
        updated_after: Option<&str>,
    ) -> AppResult<(Vec<Assignment>, Option<String>)> {
        self.updated("assignments", updated_after)
    }

    fn updated_statistics(
        &self,
        updated_after: Option<&str>,
    ) -> AppResult<(Vec<ReviewStatistic>, Option<String>)> {
        self.updated("review_statistics", updated_after)
    }

    fn updated_study_materials(
        &self,
        updated_after: Option<&str>,
    ) -> AppResult<(Vec<StudyMaterial>, Option<String>)> {
        self.updated("study_materials", updated_after)
    }

    fn srs_systems(&self) -> AppResult<Vec<SrsSystem>> {
        Ok(self.updated("spaced_repetition_systems", None)?.0)
    }

    /// Downloads everything in a collection that was updated after a time, or all there is. Also
    /// returns when the newest of it was updated.
    fn updated<T>(
        &self,
        collection: &str,
        updated_after: Option<&str>,
    ) -> AppResult<(Vec<T>, Option<String>)>
    where
        T: for<'de> Deserialize<'de>,
    {
        let mut items = Vec::new();
        let mut updated_at = None;
        let mut next_url = Some(match updated_after {
            Some(time) => self.url(&format!("{collection}?updated_after={time}")),
            None => self.url(collection),
        });
        while let Some(url) = next_url {
            // The token must not be sent anywhere else.
            if !url.starts_with(&format!("{}/", self.base)) {
                return Err(format!("unexpected page address {url}").into());
            }
            let page: CollectionResponse<T> = retry(|| self.get_json(&url))?;
            items.extend(page.data);
            updated_at = updated_at.or(page.data_updated_at);
            next_url = page.pages.and_then(|pages| pages.next_url);
        }
        Ok((items, updated_at))
    }

    fn user(&self) -> AppResult<Account> {
        let response: UserResponse = self.get_json(&self.url("user"))?;
        Ok(response.data)
    }

    fn assignment(&self, id: u64) -> AppResult<Assignment> {
        retry(|| self.get_json(&self.url(&format!("assignments/{id}"))))
    }

    fn subjects(&self, subject_ids: &[u64]) -> AppResult<Vec<ApiResource<SubjectData>>> {
        let mut subjects = Vec::new();
        for chunk in subject_ids.chunks(100) {
            let ids = join_ids(chunk);
            let url = self.url(&format!("subjects?ids={ids}"));
            let page: CollectionResponse<ApiResource<SubjectData>> = self.get_json(&url)?;
            subjects.extend(page.data);
        }

        let requested_order: HashMap<u64, usize> = subject_ids
            .iter()
            .enumerate()
            .map(|(index, id)| (*id, index))
            .collect();
        subjects.sort_by_key(|subject| {
            requested_order
                .get(&subject.id)
                .copied()
                .unwrap_or(usize::MAX)
        });
        Ok(subjects)
    }

    fn start_assignment(
        &self,
        assignment_id: u64,
        started_at: Option<DateTime<Utc>>,
    ) -> AppResult<Assignment> {
        let url = self.url(&format!("assignments/{assignment_id}/start"));
        let mut body = serde_json::json!({ "assignment": {} });
        if let Some(time) = started_at {
            body["assignment"]["started_at"] = api_time(time).into();
        }
        let response = retry(|| self.put_json(&url, body.clone()))?;
        Ok(serde_json::from_value(response)?)
    }

    /// Returns the resulting assignment, if WaniKani reports it.
    fn create_review(
        &self,
        subject_id: u64,
        incorrect_meaning_answers: u32,
        incorrect_reading_answers: u32,
        created_at: Option<DateTime<Utc>>,
    ) -> AppResult<Option<Assignment>> {
        let mut body = serde_json::json!({
            "review": {
                "subject_id": subject_id,
                "incorrect_meaning_answers": incorrect_meaning_answers,
                "incorrect_reading_answers": incorrect_reading_answers
            }
        });
        if let Some(time) = created_at {
            body["review"]["created_at"] = api_time(time).into();
        }
        let url = self.url("reviews");
        let response = retry(|| self.post_json(&url, body.clone()))?;
        let assignment = response.pointer("/resources_updated/assignment").cloned();
        Ok(assignment.and_then(|json| serde_json::from_value(json).ok()))
    }

    fn add_meaning_synonym(&self, subject_id: u64, synonym: &str) -> AppResult<()> {
        let synonym = synonym.trim();
        if synonym.is_empty() {
            return Err("synonym cannot be empty".into());
        }

        let existing = self.study_material_for_subject(subject_id)?;
        match existing {
            Some(material) => {
                let mut synonyms = material.data.meaning_synonyms;
                if !synonyms
                    .iter()
                    .any(|existing| normalize_answer(existing) == normalize_answer(synonym))
                {
                    synonyms.push(synonym.to_string());
                }

                let body = serde_json::json!({
                    "study_material": {
                        "meaning_synonyms": synonyms
                    }
                });
                self.put_json(&self.url(&format!("study_materials/{}", material.id)), body)?;
            }
            None => {
                let body = serde_json::json!({
                    "study_material": {
                        "subject_id": subject_id,
                        "meaning_synonyms": [synonym]
                    }
                });
                self.post_json(&self.url("study_materials"), body)?;
            }
        }

        Ok(())
    }

    fn study_material_for_subject(&self, subject_id: u64) -> AppResult<Option<StudyMaterial>> {
        let url = self.url(&format!("study_materials?subject_ids={subject_id}"));
        let page: CollectionResponse<StudyMaterial> = self.get_json(&url)?;
        Ok(page.data.into_iter().next())
    }

    fn get_json<T>(&self, url: &str) -> AppResult<T>
    where
        T: for<'de> Deserialize<'de>,
    {
        let response = self
            .agent
            .get(url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Wanikani-Revision", "20170710")
            .call()
            .map_err(ApiError::from)?;
        Ok(response.into_json()?)
    }

    fn put_json(&self, url: &str, body: serde_json::Value) -> AppResult<serde_json::Value> {
        let response = self
            .agent
            .put(url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Wanikani-Revision", "20170710")
            .send_json(body)
            .map_err(ApiError::from)?;
        Ok(response.into_json()?)
    }

    fn post_json(&self, url: &str, body: serde_json::Value) -> AppResult<serde_json::Value> {
        let response = self
            .agent
            .post(url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Wanikani-Revision", "20170710")
            .send_json(body)
            .map_err(ApiError::from)?;
        Ok(response.into_json()?)
    }
}

/// Formats a time like WaniKani does.
fn api_time(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// Runs a request again if it failed for a reason that may pass.
fn retry<T>(request: impl Fn() -> AppResult<T>) -> AppResult<T> {
    for attempt in 0..RETRIES {
        let error = match request() {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let delay = error
            .downcast_ref::<ApiError>()
            .and_then(|error| error.retry_delay(attempt));
        match delay {
            Some(delay) => thread::sleep(delay),
            None => return Err(error),
        }
    }
    request()
}

#[derive(Debug)]
struct ApiError {
    message: String,
    /// The HTTP status, or `None` if there was no response.
    status: Option<u16>,
    /// When the rate limit resets, in seconds since the epoch.
    rate_limit_reset: Option<i64>,
}

impl ApiError {
    /// How long to wait before trying again, or `None` if that would not help.
    fn retry_delay(&self, attempt: u32) -> Option<Duration> {
        let backoff = RETRY_DELAY * 2u32.pow(attempt);
        match self.status {
            Some(429) => Some(match self.rate_limit_reset {
                Some(reset) => {
                    let seconds = (reset - Utc::now().timestamp() + 1).clamp(0, 60);
                    Duration::from_secs(seconds.unsigned_abs())
                }
                None => backoff,
            }),
            None | Some(500..) => Some(backoff),
            Some(_) => None,
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for ApiError {}

impl From<ureq::Error> for ApiError {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::Status(code, response) => {
                let rate_limit_reset = response
                    .header("RateLimit-Reset")
                    .and_then(|reset| reset.parse().ok());
                let body = response
                    .into_string()
                    .unwrap_or_else(|_| "no response body".to_string());
                Self {
                    message: format!("WaniKani returned HTTP {code}: {body}"),
                    status: Some(code),
                    rate_limit_reset,
                }
            }
            ureq::Error::Transport(transport) => Self {
                message: format!("network error: {transport}"),
                status: None,
                rate_limit_reset: None,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ApiResource<T> {
    id: u64,
    object: String,
    data: T,
}

#[derive(Debug, Deserialize)]
struct CollectionResponse<T> {
    data: Vec<T>,
    #[serde(default)]
    data_updated_at: Option<String>,
    #[serde(default)]
    pages: Option<Pages>,
}

#[derive(Debug, Deserialize)]
struct Pages {
    next_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UserResponse {
    data: Account,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SubjectData {
    #[serde(default)]
    characters: Option<String>,
    slug: String,
    #[serde(default)]
    level: u64,
    #[serde(default)]
    lesson_position: u64,
    #[serde(default)]
    spaced_repetition_system_id: Option<u64>,
    #[serde(default)]
    meanings: Vec<Meaning>,
    #[serde(default)]
    readings: Vec<Reading>,
    #[serde(default)]
    meaning_mnemonic: Option<String>,
    #[serde(default)]
    reading_mnemonic: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Meaning {
    meaning: String,
    #[serde(default)]
    accepted_answer: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Reading {
    reading: String,
    #[serde(default)]
    accepted_answer: bool,
    /// For kanji: "onyomi", "kunyomi" or "nanori".
    #[serde(default, rename = "type")]
    kind: Option<String>,
}

impl ApiResource<SubjectData> {
    /// The Japanese text, which some radicals lack because WaniKani only has an image for them.
    fn characters(&self) -> Option<&str> {
        self.data
            .characters
            .as_deref()
            .filter(|characters| !characters.is_empty())
    }

    fn display_name(&self) -> String {
        self.characters().unwrap_or(&self.data.slug).to_string()
    }

    fn kind_label(&self) -> &str {
        match self.object.as_str() {
            "radical" => "Radical",
            "kanji" => "Kanji",
            "vocabulary" => "Vocabulary",
            "kana_vocabulary" => "Kana vocabulary",
            _ => "Subject",
        }
    }

    fn kind_color(&self) -> Color {
        match self.object.as_str() {
            "radical" => RADICAL_COLOR,
            "kanji" => KANJI_COLOR,
            "vocabulary" | "kana_vocabulary" => VOCABULARY_COLOR,
            _ => Color::DarkGray,
        }
    }

    fn accepted_meanings(&self) -> Vec<String> {
        let accepted: Vec<String> = self
            .data
            .meanings
            .iter()
            .filter(|meaning| meaning.accepted_answer)
            .map(|meaning| meaning.meaning.clone())
            .collect();

        if accepted.is_empty() {
            self.data
                .meanings
                .iter()
                .map(|meaning| meaning.meaning.clone())
                .collect()
        } else {
            accepted
        }
    }

    fn accepted_readings(&self) -> Vec<String> {
        let accepted: Vec<String> = self
            .data
            .readings
            .iter()
            .filter(|reading| reading.accepted_answer)
            .map(|reading| reading.reading.clone())
            .collect();

        if accepted.is_empty() {
            self.data
                .readings
                .iter()
                .map(|reading| reading.reading.clone())
                .collect()
        } else {
            accepted
        }
    }

    /// A hint asking for the wanted reading when `typed` is another reading of this kanji, such
    /// as its kun'yomi when the on'yomi is wanted.
    fn other_reading_hint(&self, typed: &str) -> Option<String> {
        if self.object != "kanji" || matches_answer(typed, &self.accepted_readings()) {
            return None;
        }
        let normalized = normalize_answer(typed);
        let other = self.data.readings.iter().find(|reading| {
            !reading.accepted_answer && normalize_answer(&reading.reading) == normalized
        })?;
        let wanted: Vec<&str> = self
            .data
            .readings
            .iter()
            .filter(|reading| reading.accepted_answer)
            .filter_map(|reading| reading.kind.as_deref().map(reading_kind_label))
            .fold(Vec::new(), |mut kinds, kind| {
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
                kinds
            });
        let typed_kind = other.kind.as_deref().map(reading_kind_label);
        Some(match (typed_kind, wanted.as_slice()) {
            (Some(typed_kind), [_, ..]) => {
                format!(
                    "That is the {typed_kind}. Type the {} instead.",
                    wanted.join(" or ")
                )
            }
            (None, [_, ..]) => format!("Type the {} instead.", wanted.join(" or ")),
            _ => "That is another reading of this kanji. Type the wanted one.".to_string(),
        })
    }

    fn has_reading_question(&self) -> bool {
        matches!(self.object.as_str(), "kanji" | "vocabulary")
            && !self.accepted_readings().is_empty()
    }
}

/// Converts romaji to hiragana, with "nn" as ん like in Japanese keyboards. Before a vowel the last
/// n starts the next kana, so both "onna" and "onnna" are おんな. Before y "nn" is always ん, so
/// "shinnyuu" is しんゆう and "konnnyaku" is こんにゃく.
fn to_hiragana(text: &str) -> String {
    let is_n = |character: char| matches!(character, 'n' | 'N');
    let mut converted = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(is_n) {
        converted.push_str(&rest[..start]);
        let run = &rest[start..];
        let end = run.find(|character| !is_n(character)).unwrap_or(run.len());
        rest = &run[end..];
        let before_vowel = rest.starts_with(|character: char| "aiueoAIUEO".contains(character));
        let before_y = rest.starts_with(['y', 'Y']);
        let starts_kana = before_vowel || (before_y && end % 2 == 1);
        let count = if starts_kana { end - 1 } else { end };
        converted.extend(std::iter::repeat_n('ん', count.div_ceil(2)));
        if starts_kana {
            converted.push('n');
        }
        rest = rest.strip_prefix('\'').unwrap_or(rest);
    }
    converted.push_str(rest);
    converted.to_hiragana()
}

/// Whether `character` can be in a meaning: a Latin letter, a digit, a space, or punctuation that
/// WaniKani's meanings use, as in "Doctor's Office", "Mr. And Mrs." or "Résumé".
fn is_meaning_character(character: char) -> bool {
    let is_latin_letter = character.is_ascii_alphabetic()
        || (character.is_alphabetic() && ('\u{C0}'..='\u{24F}').contains(&character));
    is_latin_letter || character.is_ascii_digit() || " '’-.,?!()/".contains(character)
}

/// Whether `character` is a hiragana or katakana in use today, or the long vowel mark ー. Leaves out
/// half-width katakana and obsolete kana like ゐ.
fn is_standard_kana(character: char) -> bool {
    matches!(character, 'ぁ'..='ゖ' | 'ァ'..='ヶ' | 'ー')
        && !matches!(character, 'ゐ' | 'ゑ' | 'ヰ' | 'ヱ')
}

/// How a kanji reading type from WaniKani is written.
fn reading_kind_label(kind: &str) -> &'static str {
    match kind {
        "onyomi" => "on'yomi",
        "kunyomi" => "kun'yomi",
        "nanori" => "nanori",
        _ => "other reading",
    }
}

fn matches_answer(answer: &str, accepted_answers: &[String]) -> bool {
    let normalized = normalize_answer(answer);
    accepted_answers
        .iter()
        .any(|candidate| normalize_answer(candidate) == normalized)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnswerGrade {
    Correct,
    Typo,
    Incorrect,
}

impl AnswerGrade {
    fn is_accepted(self) -> bool {
        matches!(self, AnswerGrade::Correct | AnswerGrade::Typo)
    }
}

fn grade_meaning_answer(answer: &str, accepted_answers: &[String]) -> AnswerGrade {
    let normalized = normalize_answer(answer);
    if normalized.is_empty() {
        return AnswerGrade::Incorrect;
    }

    let mut typo_match = false;
    for candidate in accepted_answers
        .iter()
        .flat_map(|answer| meaning_forms(answer))
    {
        if candidate == normalized {
            return AnswerGrade::Correct;
        }
        if is_meaning_typo(&normalized, &candidate) {
            typo_match = true;
        }
    }

    if typo_match {
        AnswerGrade::Typo
    } else {
        AnswerGrade::Incorrect
    }
}

/// The normalized forms a meaning may be typed in: the meaning itself and, when it
/// ends with the word "something" (as in "To Lose Something"), the meaning without it.
fn meaning_forms(meaning: &str) -> Vec<String> {
    let mut forms = vec![normalize_answer(meaning)];
    let words: Vec<&str> = meaning.split_whitespace().collect();
    if let Some((last, rest)) = words.split_last() {
        if !rest.is_empty() && last.eq_ignore_ascii_case("something") {
            forms.push(normalize_answer(&rest.join(" ")));
        }
    }
    forms
}

fn is_meaning_typo(answer: &str, candidate: &str) -> bool {
    let min_len = answer.chars().count().min(candidate.chars().count());
    if min_len < 4 {
        return false;
    }

    let distance = damerau_levenshtein(answer, candidate);
    let threshold = if min_len >= 8 { 2 } else { 1 };
    distance <= threshold
}

fn damerau_levenshtein(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let mut distances = vec![vec![0; right.len() + 1]; left.len() + 1];

    for (index, row) in distances.iter_mut().enumerate() {
        row[0] = index;
    }
    for index in 0..=right.len() {
        distances[0][index] = index;
    }

    for i in 1..=left.len() {
        for j in 1..=right.len() {
            let substitution_cost = usize::from(left[i - 1] != right[j - 1]);
            let mut distance = (distances[i - 1][j] + 1)
                .min(distances[i][j - 1] + 1)
                .min(distances[i - 1][j - 1] + substitution_cost);

            if i > 1 && j > 1 && left[i - 1] == right[j - 2] && left[i - 2] == right[j - 1] {
                distance = distance.min(distances[i - 2][j - 2] + 1);
            }

            distances[i][j] = distance;
        }
    }

    distances[left.len()][right.len()]
}

fn normalize_answer(answer: &str) -> String {
    answer
        .trim()
        .to_lowercase()
        .chars()
        .filter(|character| !character.is_whitespace() && *character != '-' && *character != '_')
        .collect()
}

fn join_ids(ids: &[u64]) -> String {
    ids.iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn optional_join(values: Vec<String>) -> String {
    if values.is_empty() {
        "none".to_string()
    } else {
        values.join(", ")
    }
}

fn load_stored_token() -> Option<String> {
    let path = token_storage_path().ok()?;
    let token = fs::read_to_string(path).ok()?;
    let token = token.trim().to_string();
    (!token.is_empty()).then_some(token)
}

fn save_stored_token(token: &str) -> io::Result<()> {
    let path = token_storage_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, token.trim())
}

fn delete_stored_token() -> io::Result<()> {
    let path = token_storage_path()?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn token_storage_path() -> io::Result<PathBuf> {
    storage_path("token")
}

/// Where to keep the progress of an account that is not in use.
fn account_path(path: &Path, id: &str) -> PathBuf {
    let id: String = id
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
        .collect();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!("{stem}-{id}.json"))
}

/// Where to keep a file. On Unix it is a hidden file in the home directory.
fn storage_path(name: &str) -> io::Result<PathBuf> {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return Ok(PathBuf::from(appdata).join("wanikani-tui").join(name));
    }

    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return Ok(PathBuf::from(home).join(format!(".wanikani-tui-{name}")));
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "could not find APPDATA or HOME for storage",
    ))
}

fn render_feedback(
    frame: &mut Frame,
    area: Rect,
    feedback: &Feedback,
    streak: usize,
    keys: &Keymap,
) {
    let (mut title, color) = match (feedback.correct, feedback.typo_accepted) {
        (true, true) => (
            "Correct - typo accepted".to_string(),
            effects::streak_color(streak),
        ),
        (true, false) => ("Correct".to_string(), effects::streak_color(streak)),
        (false, _) => ("Incorrect".to_string(), Color::Red),
    };
    if feedback.correct {
        title.push_str(&format!(" ─ {}", effects::praise(streak)));
        if streak >= 2 {
            title.push_str(&format!(" ─ Combo x{streak}"));
        }
    }
    let style = Style::default().fg(color).add_modifier(Modifier::Bold);

    let next = keys.first(Action::Continue);
    let keys = match (feedback.correct, feedback.question) {
        (true, _) => format!(" {next}: continue "),
        (false, question) => {
            let mut hint = format!(" {next}: next  ");
            if !feedback.typed.trim().is_empty() {
                hint.push_str(&format!("{}: accept  ", keys.first(Action::Accept)));
                if question == Question::Meaning {
                    hint.push_str(&format!("{}: synonym  ", keys.first(Action::Synonym)));
                }
            }
            hint.push_str(&format!("{}: later ", keys.first(Action::Later)));
            hint
        }
    };
    let mut block = Block::default()
        .title(Line::styled(format!(" {title} "), style))
        .title_bottom(keys)
        .borders(Borders::ALL);
    if feedback.correct {
        block = block
            .border_type(BorderType::Thick)
            .border_style(Style::default().fg(color));
    }
    let panel = Paragraph::new(feedback_lines(feedback)).wrap().block(block);
    frame.render_widget(panel, area);
}

fn feedback_lines(feedback: &Feedback) -> Vec<Line> {
    vec![
        Line::from(format!("You typed: {}", feedback.typed)),
        Line::from(format!("Correct answer: {}", feedback.expected.join(", "))),
    ]
}

/// The height of the feedback panel including borders.
fn feedback_height(feedback: &Feedback, width: u16) -> u16 {
    let inner_width = usize::from(width.saturating_sub(2)).max(1);
    let rows: usize = feedback_lines(feedback)
        .iter()
        .map(|line| wrapped_rows(line, inner_width))
        .sum();
    rows as u16 + 2
}

/// How many rows a line takes when wrapped at spaces, or within words that are too long.
fn wrapped_rows(line: &Line, width: usize) -> usize {
    let text = line.to_string();
    let mut rows = 1;
    let mut used = 0;
    for word in text.split_whitespace() {
        let word_width = Span::raw(word).width();
        if used > 0 && used + 1 + word_width <= width {
            used += 1 + word_width;
            continue;
        }
        rows += usize::from(used > 0) + word_width.saturating_sub(1) / width;
        used = word_width.saturating_sub(1) % width + 1;
    }
    rows
}

/// Draws a notification in the bottom right corner.
fn render_notification(frame: &mut Frame, notification: &Notification) {
    let message = Line::from(notification.message.as_str());
    let screen = frame.area();
    let width = (message.width().max(notification.title.len() + 2) as u16 + 4).min(screen.width);
    let height = NOTIFICATION_HEIGHT.min(screen.height);
    let area = Rect::new(
        screen.right() - width,
        screen.bottom() - height,
        width,
        height,
    );

    let style = Style::default()
        .fg(SUBJECT_INK)
        .bg(notification.color)
        .add_modifier(Modifier::Bold);
    let panel = Paragraph::new(message.centered()).style(style).block(
        Block::default()
            .title(format!(" {} ", notification.title))
            .borders(Borders::ALL)
            .border_type(BorderType::Thick),
    );
    frame.render_widget(Clear, area);
    frame.render_widget(panel, area);
}

fn stat_card(title: &str, count: usize, hint: &str, color: Color) -> Paragraph {
    Paragraph::new(vec![
        Line::styled(title, Style::default().add_modifier(Modifier::Bold)),
        Line::from(""),
        Line::styled(
            count.to_string(),
            Style::default().fg(color).add_modifier(Modifier::Bold),
        ),
        Line::from(hint),
    ])
    .alignment(Alignment::Center)
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded),
    )
}

fn centered_rect(percent_x: u16, height: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(height.min(area.height)),
            Constraint::Min(0),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

fn strip_html(input: &str) -> String {
    let mut output = String::new();
    let mut in_tag = false;

    for character in input.chars() {
        match character {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => output.push(character),
            _ => {}
        }
    }

    output
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meaning_matching_ignores_case_spaces_and_hyphens() {
        let accepted = vec!["All Things".to_string()];
        assert!(matches_answer("all-things", &accepted));
        assert!(matches_answer(" ALL THINGS ", &accepted));
    }

    #[test]
    fn reading_matching_accepts_romaji_after_hiragana_conversion() {
        let accepted = vec!["\u{304c}\u{3063}\u{3053}\u{3046}".to_string()];
        let typed = to_hiragana("gakkou");
        assert!(matches_answer(&typed, &accepted));
    }

    #[test]
    fn a_double_n_is_one_kana() {
        let cases = [
            ("n", "ん"),
            ("nn", "ん"),
            ("NN", "ん"),
            ("nnnn", "んん"),
            ("honn", "ほん"),
            ("hon", "ほん"),
            ("ほnn", "ほん"),
            ("sannpo", "さんぽ"),
            ("sanpo", "さんぽ"),
            ("onna", "おんな"),
            ("onnna", "おんな"),
            ("konnnichiha", "こんにちは"),
            ("konnichiha", "こんにちは"),
            ("shinnyuu", "しんゆう"),
            ("shin'yuu", "しんゆう"),
            ("shinnnyuu", "しんにゅう"),
            ("konnnyaku", "こんにゃく"),
            ("honnya", "ほんや"),
            ("honya", "ほにゃ"),
            ("hon'ya", "ほんや"),
            ("honn'ya", "ほんや"),
            ("kin'enn", "きんえん"),
            ("inu", "いぬ"),
        ];
        for (typed, expected) in cases {
            assert_eq!(to_hiragana(typed), expected, "{typed}");
        }
    }

    #[test]
    fn meaning_grading_accepts_small_typos() {
        let accepted = vec!["angle".to_string(), "corner".to_string()];
        assert_eq!(grade_meaning_answer("angel", &accepted), AnswerGrade::Typo);
        assert_eq!(grade_meaning_answer("anglx", &accepted), AnswerGrade::Typo);
        assert_eq!(
            grade_meaning_answer("completely wrong", &accepted),
            AnswerGrade::Incorrect
        );
    }

    #[test]
    fn meaning_grading_allows_leaving_out_a_trailing_something() {
        let accepted = vec!["To Lose Something".to_string(), "Something".to_string()];
        assert_eq!(
            grade_meaning_answer("to lose", &accepted),
            AnswerGrade::Correct
        );
        assert_eq!(
            grade_meaning_answer("to lose something", &accepted),
            AnswerGrade::Correct
        );
        assert_eq!(
            grade_meaning_answer("to loose", &accepted),
            AnswerGrade::Typo
        );
        assert_eq!(
            grade_meaning_answer("something", &accepted),
            AnswerGrade::Correct
        );
        assert_eq!(
            grade_meaning_answer("to", &accepted),
            AnswerGrade::Incorrect
        );
    }

    fn app_showing(characters: &str, screen: Screen) -> TuiApp {
        let meaning = |meaning: &str| Meaning {
            meaning: meaning.to_string(),
            accepted_answer: true,
        };
        let mut app = TuiApp::new(None, Storage::default());
        app.screen = screen;
        app.subjects = vec![ApiResource {
            id: 1,
            object: "vocabulary".to_string(),
            data: SubjectData {
                characters: Some(characters.to_string()),
                slug: characters.to_string(),
                level: 1,
                lesson_position: 0,
                spaced_repetition_system_id: None,
                meanings: vec![meaning("Reincarnation")],
                readings: Vec::new(),
                meaning_mnemonic: Some("A mnemonic.".to_string()),
                reading_mnemonic: None,
            },
        }];
        app
    }

    /// Draws the app with tui_ir into a grid of text.
    fn draw_grid(app: &TuiApp, width: u16, height: u16) -> ui::Grid {
        let mut frame = Frame::new(width, height);
        app.render(&mut frame);
        ui::Grid::draw(frame)
    }

    /// Draws a frame to text, with reversed cells as full or inverted blocks.
    fn draw(app: &TuiApp, width: u16, height: u16) -> String {
        let screen = draw_grid(app, width, height).text();
        println!("{width}x{height}\n{screen}");
        screen
    }

    /// An app with reviews in the coming days and some history.
    fn app_with_dashboard() -> TuiApp {
        let mut app = TuiApp::new(None, Storage::default());
        app.screen = Screen::Menu;
        let now = Utc::now();
        let mut subjects = Vec::new();
        let mut assignments = Vec::new();
        for (index, name) in [
            "作業",
            "親友",
            "集める",
            "落ちる",
            "入場",
            "研",
            "話",
            "南東",
        ]
        .iter()
        .enumerate()
        {
            let id = index as u64 + 1;
            let object = if name.chars().count() == 1 {
                "kanji"
            } else {
                "vocabulary"
            };
            let subject = serde_json::json!({
                "id": id, "object": object, "data": { "slug": name, "characters": name }
            });
            subjects.push(serde_json::from_value(subject).unwrap());
            let available_at = now + chrono::Duration::hours(id as i64 * id as i64);
            let assignment = serde_json::json!({
                "id": id,
                "data": {
                    "subject_id": id, "srs_stage": 1, "started_at": now,
                    "available_at": available_at
                }
            });
            assignments.push(serde_json::from_value(assignment).unwrap());
        }
        let mut database = Database::default();
        database.merge(subjects, None);
        app.database = Arc::new(database);
        app.progress.merge(assignments, None);

        let today = Local::now().date_naive();
        for (ago, count) in [(0, 145), (1, 190), (3, 20), (8, 14)] {
            let date = today - chrono::Days::new(ago);
            for index in 0..count {
                let at = now - chrono::Duration::days(ago as i64);
                let is_wrong = index % 18 == 0;
                app.progress
                    .history
                    .add_review(index / 18 + 1, !is_wrong, at, date);
            }
        }
        for id in 1..=8 {
            app.progress.history.add_review(id, false, now, today);
        }
        app
    }

    #[test]
    fn the_menu_shows_widgets() {
        let app = app_with_dashboard();
        for (width, height) in [(80, 24), (120, 40)] {
            let drawn = draw(&app, width, height);
            for text in [
                "q: quit",
                "Next 24 hours: +4",
                "Study streak",
                "Best: 2",
                "Recent mistakes: 8",
                "Yesterday: 190",
                "Previous: 92.86%",
                "Ready.",
            ] {
                assert!(drawn.contains(text), "{text}");
            }
        }
    }

    #[test]
    fn the_menu_fits_any_terminal() {
        let mut empty = TuiApp::new(None, Storage::default());
        empty.screen = Screen::Menu;
        for app in [empty, app_with_dashboard()] {
            for (width, height) in [(80, 24), (40, 20), (20, 12), (5, 5), (1, 1), (250, 80)] {
                draw(&app, width, height);
            }
        }
    }

    #[test]
    fn subjects_are_drawn_as_pixel_art() {
        for screen in [Screen::ReviewQuiz, Screen::LessonStudy] {
            for (width, height) in [(80, 24), (120, 50)] {
                let drawn = draw(&app_showing("輪廻", screen), width, height);
                assert!(drawn.contains('█'));
                assert!(drawn.contains("Vocabulary"));
            }
        }
    }

    #[test]
    fn question_fits_below_detailed_pixel_art_in_a_standard_terminal() {
        let app = app_showing("輪廻", Screen::ReviewQuiz);
        let drawn = draw(&app, 80, 24);
        // The 28-pixel font: 14 rows of ink, padding and borders, then the answer box, with the
        // room left shared above and below them.
        let answer_row = drawn.lines().position(|line| line.contains("Meaning"));
        assert_eq!(answer_row, Some(19));
        assert!(drawn.contains('█'));
        assert!(drawn.contains("Esc returns to menu."));
    }

    #[test]
    fn subjects_are_pictures_where_the_terminal_shows_images() {
        let pictures = |app: &TuiApp| {
            let mut frame = Frame::new(80, 24);
            app.render(&mut frame);
            let pictures = frame.take_pictures();
            (pictures, ui::Grid::draw(frame).text())
        };
        let mut app = app_showing("輪廻", Screen::ReviewQuiz);
        let (blocks, drawn) = pictures(&app);
        assert!(blocks.is_empty());
        let answer_row = drawn.lines().position(|line| line.contains("Meaning"));

        // The same room as the pixel art, with blank cells under the picture.
        app.has_pictures = true;
        let (placed, drawn) = pictures(&app);
        assert!(!drawn.contains('█'));
        assert_eq!(
            drawn.lines().position(|line| line.contains("Meaning")),
            answer_row
        );
        assert_eq!(placed.len(), 1);
        let picture = &placed[0].picture;
        assert_eq!(
            (picture.text.as_str(), picture.lines, picture.rows),
            ("輪廻", 1, 14)
        );
        assert_eq!(placed[0].area, Rect::new(1, 2, 78, 16));
        assert_eq!(picture.background, VOCABULARY_COLOR);
    }

    #[test]
    fn the_subject_and_the_answer_are_in_the_middle_of_the_screen() {
        let mut app = app_showing("輪", Screen::ReviewQuiz);
        app.has_pictures = true;
        for (width, height) in [(80, 60), (273, 75), (120, 31)] {
            let mut frame = Frame::new(width, height);
            app.render(&mut frame);
            let header_top = frame.take_pictures()[0].area.y - 1;
            let drawn = ui::Grid::draw(frame).text();
            let answer_row = drawn
                .lines()
                .position(|line| line.contains("Meaning"))
                .unwrap() as u16;
            // The rows between the answer box, which is three rows, and the status, the last.
            let below = (height - 1) - (answer_row + 3);
            assert!(
                header_top.abs_diff(below) <= 1,
                "{width}x{height}: {header_top} above, {below} below"
            );
        }
    }

    #[test]
    fn long_feedback_takes_the_room_above_the_subject_first() {
        let mut app = app_showing("輪", Screen::ReviewQuiz);
        app.has_pictures = true;
        let header_top = |app: &TuiApp| {
            let mut frame = Frame::new(80, 60);
            app.render(&mut frame);
            frame.take_pictures()[0].area
        };
        let asking = header_top(&app);
        // About 26 rows of feedback: more than the 17 below the subject in the middle, but fewer
        // than the 31 below it at the top.
        answer(&mut app, &"wrong ".repeat(280));
        assert!(app.feedback.is_some());
        let answered = header_top(&app);
        // The subject moves up but keeps all of its rows.
        assert!(answered.y < asking.y, "{answered:?} {asking:?}");
        assert_eq!(answered.height, asking.height);
    }

    #[test]
    fn subject_background_depends_on_its_kind() {
        for (object, color) in [
            ("radical", RADICAL_COLOR),
            ("kanji", KANJI_COLOR),
            ("vocabulary", VOCABULARY_COLOR),
            ("kana_vocabulary", VOCABULARY_COLOR),
        ] {
            for (screen, height) in [
                (Screen::ReviewQuiz, 24),
                (Screen::LessonStudy, 24),
                (Screen::ReviewQuiz, 9), // plain text
            ] {
                let mut app = app_showing("輪", screen);
                app.subjects[0].object = object.to_string();
                let grid = draw_grid(&app, 80, height);

                // The panel is filled from side to side. Its border keeps the terminal's colors.
                let color = Color::Indexed(color.index().unwrap());
                let top = (0..height as usize)
                    .find(|y| grid.style(2, *y).bg == color)
                    .unwrap()
                    - 1;
                for x in 1..79 {
                    assert_eq!(grid.style(x, top + 1).bg, color, "{object} column {x}");
                }
                assert_eq!(grid.style(0, top + 1).bg, Color::Reset);
                assert_eq!(grid.style(40, top).bg, Color::Reset);
                // So are the titles and the progress bar in the borders.
                let bottom = (0..height as usize)
                    .rev()
                    .find(|y| grid.style(2, *y).bg == color)
                    .unwrap()
                    + 1;
                assert_eq!(grid.style(1, top).bg, Color::Reset);
                if screen == Screen::LessonStudy {
                    // The only lesson is shown, so the bar is full.
                    assert_eq!(grid.style(1, bottom).fg, Color::Indexed(2));
                }
                assert_eq!(grid.style(1, bottom).bg, Color::Reset);
                let ink = Color::Indexed(SUBJECT_INK.index().unwrap());
                let mut cells = (2..78).flat_map(|x| (top + 1..top + 3).map(move |y| (x, y)));
                assert!(cells.any(|(x, y)| grid.style(x, y).fg == ink));
            }
        }
    }

    #[test]
    fn small_terminals_show_subjects_as_text() {
        let drawn = draw(&app_showing("輪", Screen::ReviewQuiz), 60, 9);
        assert!(drawn.contains('輪'));
        assert!(!drawn.contains('█'));
    }

    #[test]
    fn feedback_fits_below_pixel_art_in_a_standard_terminal() {
        let mut app = app_showing("輪廻", Screen::ReviewQuiz);
        app.feedback = Some(Feedback {
            shown_at: Instant::now(),
            previous_streak: 0,
            correct: false,
            typo_accepted: false,
            typed: "wheel".to_string(),
            expected: vec!["Reincarnation".to_string()],
            action: FeedbackAction::ContinueQuestion,
            question: Question::Meaning,
            is_saved: false,
        });
        let drawn = draw(&app, 80, 24);
        assert!(drawn.contains('█'));
        assert!(drawn.contains("Correct answer: Reincarnation"));
        assert!(drawn.contains("a: accept  s: synonym  d: later"));
        assert!(drawn.contains("Enter: next"));
    }

    fn answer(app: &mut TuiApp, text: &str) {
        app.answer_input = text.to_string();
        app.grade_answer(SessionMode::Reviews);
    }

    /// Moves the current feedback into the past, as if its animation were over.
    fn finish_celebration(app: &mut TuiApp) {
        let feedback = app.feedback.as_mut().unwrap();
        feedback.shown_at = Instant::now().checked_sub(effects::FLASH).unwrap();
    }

    #[test]
    fn streak_counts_correct_answers_in_a_row() {
        let mut app = app_showing("輪", Screen::ReviewQuiz);
        for _ in 0..3 {
            answer(&mut app, "reincarnation");
        }
        assert_eq!((app.streak, app.best_streak), (3, 3));
        answer(&mut app, "wheel");
        assert_eq!((app.streak, app.best_streak), (0, 3));
        answer(&mut app, "reincarnation");
        assert_eq!((app.streak, app.best_streak), (1, 3));
    }

    #[test]
    fn accepting_a_wrong_answer_restores_the_streak() {
        let mut app = app_showing("輪", Screen::ReviewQuiz);
        for _ in 0..3 {
            answer(&mut app, "reincarnation");
        }
        answer(&mut app, "wheel");
        app.accept_feedback_answer(false);
        assert_eq!((app.streak, app.best_streak), (4, 4));
    }

    #[test]
    fn correct_answers_are_celebrated_for_a_moment() {
        let mut app = app_showing("輪廻", Screen::ReviewQuiz);
        for _ in 0..5 {
            answer(&mut app, "reincarnation");
        }
        assert!(app.is_animating());
        // Wide characters are followed by a filler cell.
        let drawn = draw(&app, 80, 24).replace(' ', "");
        assert!(drawn.contains("絶好調！"));
        assert!(drawn.contains("Combox5"));

        finish_celebration(&mut app);
        assert!(!app.is_animating());
        assert!(draw(&app, 80, 24).replace(' ', "").contains("絶好調！"));
    }

    #[test]
    fn wrong_answers_are_not_celebrated() {
        let mut app = app_showing("輪廻", Screen::ReviewQuiz);
        answer(&mut app, "wheel");
        assert!(!app.is_animating());
        assert!(!draw(&app, 80, 24).contains("Combo"));
    }

    #[test]
    fn level_ups_are_shown_for_a_second() {
        let mut app = app_showing("輪廻", Screen::ReviewQuiz);
        app.record_srs_change(SrsChange { from: 4, to: 5 }, "輪廻");
        assert_eq!(app.level_ups, 1);
        assert!(app.is_animating());
        for (width, height) in [(80, 24), (30, 10), (10, 2)] {
            let drawn = draw(&app, width, height);
            assert_eq!(width >= 30, drawn.contains("LEVEL UP!"));
        }
        let drawn = draw(&app, 80, 24);
        assert!(drawn.contains("Apprentice IV → Guru I"));
        // It leaves the answer box alone.
        assert!(drawn.contains("Meaning"));

        app.notification.as_mut().unwrap().shown_at =
            Instant::now().checked_sub(NOTIFICATION_DURATION).unwrap();
        assert!(!app.is_animating());
        assert!(!draw(&app, 80, 24).contains("LEVEL UP!"));
    }

    #[test]
    fn items_that_do_not_level_up_are_not_announced() {
        let mut app = app_showing("輪廻", Screen::ReviewQuiz);
        app.record_srs_change(SrsChange { from: 5, to: 3 }, "輪廻");
        app.record_srs_change(SrsChange { from: 1, to: 1 }, "輪廻");
        assert_eq!(app.level_ups, 0);
        assert!(app.notification.is_none());
    }

    /// Serves `responses` (status, extra header, body) in order on a local port, then returns the
    /// request lines and bodies it got.
    fn mock_server(
        responses: Vec<(u16, &'static str, String)>,
    ) -> (WaniKaniClient, thread::JoinHandle<Vec<String>>) {
        use std::io::{BufRead, BufReader, Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let client = WaniKaniClient::with_base("token".to_string(), base.clone());
        let server = thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, header, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut content = vec![0; length];
                reader.read_exact(&mut content).unwrap();
                requests.push(format!(
                    "{} {}",
                    request.trim().trim_end_matches(" HTTP/1.1"),
                    String::from_utf8(content).unwrap()
                ));
                let body = body.replace("BASE", &base);
                write!(
                    stream,
                    "HTTP/1.1 {status} X\r\n{header}Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            requests
        });
        (client, server)
    }

    fn assignment_json(id: u64, stage: u64, available_at: &str) -> String {
        format!(
            r#"{{"id":4{id},"object":"assignment","data_updated_at":"2026-01-01T00:00:00Z","data":{{
            "subject_id":{id},"srs_stage":{stage},"unlocked_at":"2020-01-01T00:00:00Z",
            "started_at":"2020-01-01T00:00:00Z","available_at":"{available_at}","hidden":false}}}}"#
        )
    }

    fn review_response() -> String {
        let assignment = assignment_json(1, 5, "2099-01-01T00:00:00Z");
        format!(r#"{{"data":{{}},"resources_updated":{{"assignment":{assignment}}}}}"#)
    }

    fn progress() -> Progress {
        let mut progress = Progress::default();
        let account = r#"{"id":"me","username":"someone"}"#;
        progress.account = serde_json::from_str(account).unwrap();
        let due = |id| assignment_json(id, 4, "2020-01-02T00:00:00Z");
        let assignments = [due(1), due(7)].map(|json| serde_json::from_str(&json).unwrap());
        progress.merge(assignments.into(), Some("2020-01-02T00:00:00Z".to_string()));
        progress.merge_statistics(Vec::new(), None);
        progress
    }

    fn subject_json(id: u64) -> String {
        format!(r#"{{"id":{id},"object":"kanji","data":{{"characters":"輪","slug":"輪"}}}}"#)
    }

    /// Handles background events until `count` of them have arrived.
    fn handle_events(app: &mut TuiApp, count: usize) {
        for _ in 0..count {
            let event = app.events.recv_timeout(Duration::from_secs(10)).unwrap();
            app.handle_background_event(event);
        }
    }

    fn app_reviewing(client: WaniKaniClient) -> TuiApp {
        let mut app = app_showing("輪", Screen::ReviewQuiz);
        app.client = Some(client);
        app.is_verified = true;
        app.progress = progress();
        app
    }

    #[test]
    fn reviews_are_saved_in_the_background() {
        let (client, server) = mock_server(vec![(200, "", review_response())]);
        let mut app = app_reviewing(client);
        answer(&mut app, "wheel");
        app.resolve_review_feedback();

        // The session moves on at once, and does not offer the item again.
        assert_eq!(app.screen, Screen::Done(SessionMode::Reviews));
        assert_eq!(app.unsent(), 1);
        assert_eq!(app.available_count(SessionMode::Reviews), 1);

        handle_events(&mut app, 1);
        assert_eq!(app.unsent(), 0);
        assert_eq!(app.level_ups, 0); // it was wrong
        assert!(app.error.is_none());
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("POST /reviews "));
        let (_, body) = requests[0].split_once('{').unwrap();
        let body: serde_json::Value = serde_json::from_str(&format!("{{{body}")).unwrap();
        assert_eq!(
            body,
            serde_json::json!({ "review": {
                "subject_id": 1,
                "incorrect_meaning_answers": 1,
                "incorrect_reading_answers": 0
            }})
        );
    }

    #[test]
    fn correct_answers_are_saved_at_once_and_only_once() {
        let (client, server) = mock_server(vec![(200, "", review_response())]);
        let mut app = app_reviewing(client);
        answer(&mut app, "reincarnation");
        assert!(app.feedback.is_some());
        assert_eq!(app.unsent(), 1);

        // It is saved while the feedback is still showing.
        handle_events(&mut app, 1);
        assert_eq!((app.unsent(), app.level_ups), (0, 1));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.screen, Screen::Done(SessionMode::Reviews));
        assert_eq!(app.unsent(), 0);
        assert_eq!(server.join().unwrap().len(), 1);
    }

    #[test]
    fn wrong_answers_are_saved_after_the_chance_to_accept_them() {
        for (code, wrong) in [(KeyCode::Char('a'), 0), (KeyCode::Enter, 1)] {
            let (client, server) = mock_server(vec![(200, "", review_response())]);
            let mut app = app_reviewing(client);
            answer(&mut app, "wheel");
            assert_eq!(app.unsent(), 0);
            app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
            assert_eq!(app.unsent(), 1);
            handle_events(&mut app, 1);
            let requests = server.join().unwrap();
            assert!(requests[0].contains(&format!(r#""incorrect_meaning_answers":{wrong}"#)));
        }
    }

    #[test]
    fn lessons_are_started_as_soon_as_the_last_answer_is_correct() {
        let started = assignment_json(1, 1, "2099-01-01T00:00:00Z");
        let (client, server) = mock_server(vec![(200, "", started)]);
        let mut app = app_reviewing(client);
        app.screen = Screen::LessonQuiz;
        let lesson = assignment_json(1, 0, "2020-01-01T00:00:00Z").replace(
            r#""started_at":"2020-01-01T00:00:00Z""#,
            r#""started_at":null"#,
        );
        app.progress
            .merge(vec![serde_json::from_str(&lesson).unwrap()], None);
        assert_eq!(app.available(SessionMode::Lessons), [1]);
        app.answer_input = "reincarnation".to_string();
        app.grade_answer(SessionMode::Lessons);
        assert_eq!(app.unsent(), 1);
        handle_events(&mut app, 1);
        app.resolve_lesson_feedback();
        assert_eq!(app.unsent(), 0);
        assert!(app.error.is_none());
        assert!(server.join().unwrap()[0].starts_with("PUT /assignments/41/start"));
    }

    /// An app reviewing two items with readings, of which the first is shown.
    fn app_reviewing_two() -> TuiApp {
        let mut app = app_showing("輪", Screen::ReviewQuiz);
        app.subjects[0].data.readings = vec![Reading {
            reading: "りん".to_string(),
            accepted_answer: true,
            kind: None,
        }];
        let mut second = app.subjects[0].clone();
        second.id = 2;
        app.subjects.push(second);
        app
    }

    fn press(app: &mut TuiApp, code: KeyCode) {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn subject_ids(app: &TuiApp) -> Vec<u64> {
        app.subjects.iter().map(|subject| subject.id).collect()
    }

    #[test]
    fn wrong_answers_can_be_asked_again_later() {
        let mut app = app_reviewing_two();
        app.streak = 3;
        answer(&mut app, "wheel");
        press(&mut app, KeyCode::Char('d'));

        // As if it had not been answered, and nothing is saved.
        assert!(app.feedback.is_none() && app.answer_input.is_empty());
        assert_eq!(subject_ids(&app), [2, 1]);
        assert_eq!((app.subject_index, app.question), (0, Question::Meaning));
        assert_eq!((app.total_answers, app.streak), (0, 3));
        assert_eq!(app.incorrect_meaning_answers, 0);
        assert_eq!(app.unsent(), 0);
    }

    #[test]
    fn postponed_items_continue_where_they_were() {
        let mut app = app_reviewing_two();
        answer(&mut app, "wheel");
        press(&mut app, KeyCode::Enter);
        answer(&mut app, "wa");
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(subject_ids(&app), [2, 1]);
        assert_eq!(app.question, Question::Meaning);
        assert_eq!(app.incorrect_meaning_answers, 0);

        answer(&mut app, "reincarnation");
        press(&mut app, KeyCode::Enter);
        answer(&mut app, "rin");
        press(&mut app, KeyCode::Enter);

        // Only the reading is asked again, and the wrong meaning still counts.
        assert_eq!((app.subject_index, app.question), (1, Question::Reading));
        assert_eq!(app.incorrect_meaning_answers, 1);
        assert_eq!(app.incorrect_reading_answers, 0);
        answer(&mut app, "rin");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Done(SessionMode::Reviews));
        assert_eq!((app.correct_answers, app.total_answers), (3, 4));
    }

    #[test]
    fn only_wrong_answers_can_be_asked_again_later() {
        let mut app = app_reviewing_two();
        answer(&mut app, "reincarnation");
        press(&mut app, KeyCode::Char('d'));
        assert!(app.feedback.is_some());
        assert_eq!(subject_ids(&app), [1, 2]);

        // The last item is asked again right away, also if nothing was typed.
        let mut app = app_showing("輪", Screen::LessonQuiz);
        app.grade_answer(SessionMode::Lessons);
        assert!(draw(&app, 80, 24).contains("d: later"));
        press(&mut app, KeyCode::Char('d'));
        assert!(app.feedback.is_none());
        assert_eq!((app.subject_index, app.total_answers), (0, 0));
        assert_eq!(app.screen, Screen::LessonQuiz);
    }

    #[test]
    fn saving_waits_for_the_rate_limit_and_server_errors() {
        let (client, server) = mock_server(vec![
            (
                429,
                "RateLimit-Reset: 1\r\n",
                "Rate Limit Exceeded".to_string(),
            ),
            (503, "", String::new()),
            (200, "", review_response()),
        ]);
        let mut app = app_reviewing(client);
        app.submit_current_review();
        handle_events(&mut app, 1);
        assert!(app.error.is_none());
        assert_eq!(app.level_ups, 1);
        assert_eq!(server.join().unwrap().len(), 3);
    }

    #[test]
    fn failing_to_save_is_reported_and_cancels_quitting() {
        let due = || assignment_json(1, 4, "2020-01-02T00:00:00Z");
        let (client, server) = mock_server(vec![
            (422, "", "nope".to_string()),
            (200, "", due()),
            (422, "", "nope".to_string()),
            (200, "", due()),
        ]);
        let mut app = app_reviewing(client);
        app.submit_current_review();
        app.should_quit = true;
        assert!(draw(&app, 80, 24).contains("SENDING"));
        handle_events(&mut app, 1);
        app.work();
        handle_events(&mut app, 1);
        assert!(!app.should_quit);
        assert!(app.error.as_deref().unwrap().contains("review of 輪"));
        assert_eq!(app.unsent(), 0);
        server.join().unwrap();
    }

    #[test]
    fn a_second_ctrl_c_quits_without_waiting() {
        let mut app = app_showing("輪", Screen::ReviewQuiz);
        app.sending = Some(0);
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        app.handle_key(ctrl_c);
        assert!(app.should_quit && !app.force_quit);
        app.handle_key(ctrl_c);
        assert!(app.force_quit);
    }

    /// A client of a server that cannot be reached.
    fn changes(app: &TuiApp) -> Vec<(u64, ChangeKind)> {
        let changes = app.progress.changes().iter();
        changes
            .map(|change| (change.subject_id, change.kind.clone()))
            .collect()
    }

    #[test]
    fn anki_mode_shows_the_answer_to_grade() {
        let mut app = app_reviewing_two();
        app.anki = true;
        assert!(draw(&app, 80, 24).contains("Space: show answer"));
        // Nothing is typed, and the card is not graded before it is shown.
        press(&mut app, KeyCode::Char('1'));
        assert!(!app.is_card_revealed && app.answer_input.is_empty());

        press(&mut app, KeyCode::Char(' '));
        let drawn = draw(&app, 80, 24);
        assert!(drawn.contains("Meaning: Reincarnation"));
        assert!(drawn.contains("Reading: り"));
        assert!(drawn.contains("1: again  Space: good"));
        // In the middle, with the characters as text below.
        let rows: Vec<&str> = drawn.lines().collect();
        let meaning = rows
            .iter()
            .position(|row| row.contains("Meaning:"))
            .unwrap();
        let indent = |row: &str| row.len() - row.trim_start_matches([' ', '│']).len();
        assert!(indent(rows[meaning]) > 20, "{}", rows[meaning]);
        assert_eq!(rows[meaning + 3].trim_matches([' ', '│']), "輪");
        press(&mut app, KeyCode::Char('1'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);

        assert_eq!(app.screen, Screen::Done(SessionMode::Reviews));
        let review = |wrong| ChangeKind::Review {
            incorrect_meaning_answers: wrong,
            incorrect_reading_answers: wrong,
        };
        assert_eq!(changes(&app), [(1, review(1)), (2, review(0))]);
        assert_eq!((app.correct_answers, app.total_answers), (1, 2));
        assert_eq!((app.streak, app.best_streak), (1, 1));
    }

    #[test]
    fn anki_mode_shows_unknown_lessons_again_at_the_end() {
        let mut app = app_reviewing_two();
        app.anki = true;
        app.screen = Screen::LessonQuiz;
        for key in [' ', '1', ' ', '3', ' ', '4'] {
            press(&mut app, KeyCode::Char(key));
        }
        assert_eq!(app.screen, Screen::Done(SessionMode::Lessons));
        let started = [(2, ChangeKind::StartLesson), (1, ChangeKind::StartLesson)];
        assert_eq!(changes(&app), started);
    }

    #[test]
    fn keys_can_be_changed_in_conf_files() {
        let dir = std::env::temp_dir().join(format!("wkt-app-keys-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let conf = "anki = 1\nanki_show = j\nanki_again = k\nanki_good = l, F2\nback = q";
        fs::write(dir.join("keys.conf"), conf).unwrap();
        let storage = Storage {
            config: Some(dir.clone()),
            ..Storage::default()
        };
        let mut app = TuiApp::new(None, storage);
        fs::remove_dir_all(&dir).unwrap();
        assert!(app.error.is_none(), "{:?}", app.error);
        app.subjects = app_reviewing_two().subjects;
        app.screen = Screen::ReviewQuiz;

        // The usual keys do nothing.
        press(&mut app, KeyCode::Char(' '));
        assert!(!app.is_card_revealed);
        let drawn = draw(&app, 80, 24);
        assert!(drawn.contains("j: show answer"));
        assert!(drawn.contains("q returns to menu"));
        press(&mut app, KeyCode::Char('j'));
        assert!(draw(&app, 80, 24).contains("k: again  l: good"));
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::F(2));
        assert_eq!(app.screen, Screen::Done(SessionMode::Reviews));
        assert_eq!((app.correct_answers, app.total_answers), (1, 2));

        app.screen = Screen::ExtraStudy;
        press(&mut app, KeyCode::Char('q'));
        assert_eq!(app.screen, Screen::Menu);
    }

    #[test]
    fn extra_study_asks_wrong_answers_again_and_saves_nothing() {
        let mut app = app_reviewing_two();
        app.screen = Screen::ExtraStudyQuiz;
        let answer = |app: &mut TuiApp, text: &str| {
            app.answer_input = text.to_string();
            app.grade_answer(SessionMode::ExtraStudy);
            press(app, KeyCode::Enter);
        };
        answer(&mut app, "wheel");
        assert_eq!(subject_ids(&app), [2, 1]);
        assert_eq!((app.subject_index, app.question), (0, Question::Meaning));
        for text in ["reincarnation", "りん", "reincarnation", "rin"] {
            answer(&mut app, text);
        }
        assert_eq!(app.screen, Screen::Done(SessionMode::ExtraStudy));
        assert_eq!((app.correct_answers, app.total_answers), (4, 5));
        assert_eq!((app.unsent(), app.level_ups), (0, 0));
        assert!(draw(&app, 80, 24).contains("Extra study complete"));
    }

    #[test]
    fn extra_study_offers_recent_lessons_mistakes_and_burned_items() {
        let mut app = app_with_dashboard();
        app.client = Some(offline_client());
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(app.screen, Screen::ExtraStudy);
        let drawn = draw(&app, 80, 24);
        for text in [
            "Recent lessons      8",
            "Recent mistakes     8",
            "Burned items        0",
        ] {
            assert!(drawn.contains(text), "{text}");
        }
        press(&mut app, KeyCode::Char('3'));
        assert_eq!(app.screen, Screen::ExtraStudy);
        assert_eq!(
            app.error.as_deref(),
            Some("There are no burned items to study.")
        );
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.screen, Screen::ExtraStudyQuiz);
        assert_eq!(app.subjects.len(), 8);
        assert!(draw(&app, 80, 24).contains("Extra study 1/8"));
    }

    fn offline_client() -> WaniKaniClient {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        WaniKaniClient::with_base("token".to_string(), base)
    }

    fn user_response(id: &str) -> String {
        format!(r#"{{"object":"user","data":{{"id":"{id}","username":"{id}"}}}}"#)
    }

    fn empty_page() -> String {
        r#"{"data":[],"data_updated_at":null,"pages":{"next_url":null}}"#.to_string()
    }

    #[test]
    fn saved_tokens_work_offline_and_changes_are_sent_later() {
        let mut app = app_showing("輪", Screen::Login);
        app.progress = progress();
        app.database = {
            let mut database = Database::default();
            database.merge(vec![serde_json::from_str(&subject_json(7)).unwrap()], None);
            Arc::new(database)
        };
        app.stored_token = Some("token".to_string());
        app.sign_in(offline_client());
        assert_eq!(app.screen, Screen::Menu);
        handle_events(&mut app, 1); // the failed sync
        assert!(app.is_offline && app.error.is_none());
        assert!(draw(&app, 80, 24).contains("Offline"));

        // The subject that is not downloaded is left out.
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.screen, Screen::ReviewQuiz);
        assert_eq!(subject_ids(&app), [7]);
        app.submit_current_review();
        assert_eq!((app.unsent(), app.level_ups), (1, 1));
        assert_eq!(app.available(SessionMode::Reviews), [1]);
        app.notification = None;
        assert!(draw(&app, 80, 24).contains("1 unsent"));

        // It can be closed at once.
        assert!(!app.is_sending());
        app.work();
        assert!(app.sending.is_none() && !app.is_syncing);

        // Later there is a connection, and the sync comes before the change.
        let review = review_response().replace(r#""subject_id":1"#, r#""subject_id":7"#);
        let (client, server) = mock_server(vec![
            (200, "", user_response("me")),
            (200, "", empty_page()),
            (200, "", empty_page()),
            (200, "", empty_page()),
            (200, "", empty_page()),
            (200, "", empty_page()),
            (200, "", review),
        ]);
        app.client = Some(client);
        app.retry_at = None;
        app.work();
        assert!(app.sending.is_none() && app.is_syncing);
        handle_events(&mut app, 2); // progress, finished
        assert!(!app.is_offline);
        app.work();
        handle_events(&mut app, 1);
        assert_eq!((app.unsent(), app.level_ups), (0, 1));
        assert_eq!(app.available(SessionMode::Reviews), [1]);
        let requests = server.join().unwrap();
        let updated = "updated_after=2020-01-02T00:00:00Z";
        assert_eq!(requests[2].trim(), format!("GET /assignments?{updated}"));
        assert_eq!(requests[3].trim(), "GET /review_statistics");
        assert_eq!(requests[4].trim(), "GET /study_materials");
        assert!(requests[6].starts_with("POST /reviews"));
    }

    #[test]
    fn late_changes_are_sent_with_their_time() {
        let (client, server) = mock_server(vec![(200, "", review_response())]);
        let mut app = app_reviewing(client);
        let time = "2021-02-03T04:05:06Z".parse().unwrap();
        let review = ChangeKind::Review {
            incorrect_meaning_answers: 0,
            incorrect_reading_answers: 0,
        };
        app.progress.add(1, "輪".to_string(), None, review, time);
        app.work();
        handle_events(&mut app, 1);
        let expected = r#""created_at":"2021-02-03T04:05:06.000000Z""#;
        assert!(server.join().unwrap()[0].contains(expected));
    }

    #[test]
    fn losing_the_connection_keeps_the_change() {
        let mut app = app_reviewing(offline_client());
        answer(&mut app, "reincarnation");
        handle_events(&mut app, 1);
        assert!(app.is_offline && app.error.is_none());
        assert_eq!((app.unsent(), app.level_ups), (1, 1));
        assert!(!app.is_sending());
    }

    #[test]
    fn nothing_is_sent_with_a_rejected_token() {
        let (client, server) = mock_server(vec![(401, "", "Unauthorized".to_string())]);
        let mut app = app_reviewing(client);
        answer(&mut app, "reincarnation");
        handle_events(&mut app, 1);
        assert!(app.error.as_deref().unwrap().contains("token"));
        assert_eq!(app.unsent(), 1);
        app.retry_at = None;
        app.work();
        assert!(app.sending.is_none() && !app.is_syncing);
        server.join().unwrap();
    }

    #[test]
    fn unsent_changes_stay_with_their_account() {
        let directory =
            std::env::temp_dir().join(format!("wanikani-tui-accounts-{}", std::process::id()));
        let storage = || Storage {
            progress: Some(directory.join("progress.json")),
            subjects: None,
            config: None,
        };
        let mut app = TuiApp::new(None, storage());
        app.progress = progress();
        app.subjects = app_showing("輪", Screen::Menu).subjects;
        app.submit_current_review();
        let account =
            |id: &str| serde_json::from_str(&format!(r#"{{"id":"{id}","username":""}}"#)).unwrap();
        app.switch_account(account("other"));
        assert_eq!(app.unsent(), 0);
        assert!(app.available(SessionMode::Reviews).is_empty());
        app.saver.take().unwrap().finish();

        let mut app = TuiApp::new(None, storage());
        assert_eq!(app.account_id().unwrap(), "other");
        app.switch_account(account("me"));
        assert_eq!(app.unsent(), 1);
        assert_eq!(app.available(SessionMode::Reviews), [7]);
        app.saver.take().unwrap().finish();
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn subjects_are_synced_page_by_page_and_then_incrementally() {
        let page = |ids: &[u64], next: &str, updated: &str| {
            let subjects: Vec<String> = ids.iter().map(|id| subject_json(*id)).collect();
            format!(
                r#"{{"data":[{}],"data_updated_at":{updated},"pages":{{"next_url":{next}}}}}"#,
                subjects.join(",")
            )
        };
        let time = r#""2026-01-02T03:04:05.000000Z""#;
        let study_materials = format!(
            r#"{{"data":[{{"id":9,"object":"study_material","data_updated_at":{time},
            "data":{{"subject_id":1,"meaning_synonyms":["single minded"]}}}}],
            "data_updated_at":{time},"pages":{{"next_url":null}}}}"#
        );
        let (client, server) = mock_server(vec![
            (200, "", user_response("me")),
            (200, "", empty_page()),
            (200, "", empty_page()),
            (200, "", empty_page()),
            (200, "", study_materials),
            (
                200,
                "",
                page(&[1, 2], r#""BASE/subjects?page_after_id=2""#, time),
            ),
            (200, "", page(&[3], "null", time)),
            (200, "", user_response("me")),
            (200, "", empty_page()),
            (200, "", empty_page()),
            (200, "", empty_page()),
            (200, "", empty_page()),
            (200, "", page(&[], "null", "null")),
        ]);
        let directory = std::env::temp_dir().join(format!("wanikani-tui-{}", std::process::id()));
        let path = directory.join("subjects.json");

        let mut app = app_showing("輪", Screen::Menu);
        app.client = Some(client.clone());
        app.progress = progress();
        app.database_path = Some(path.clone());
        app.start_sync();
        handle_events(&mut app, 4); // stored copy, progress, updated copy, finished
        app.start_sync();
        handle_events(&mut app, 2); // progress, finished
        assert_eq!(Database::load(&path).updated_at, app.database.updated_at);
        fs::remove_dir_all(&directory).unwrap();

        assert!(app.status.is_none(), "{:?}", app.status);
        assert_eq!(app.progress.meaning_synonyms(1), ["single minded"]);
        let requests = server.join().unwrap();
        let requests_for = |collection: &str| {
            requests
                .iter()
                .map(|request| request.trim())
                .filter(|request| request.starts_with(&format!("GET /{collection}")))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            requests_for("subjects"),
            [
                "GET /subjects",
                "GET /subjects?page_after_id=2",
                "GET /subjects?updated_after=2026-01-02T03:04:05.000000Z",
            ]
        );
        assert_eq!(
            requests_for("study_materials"),
            [
                "GET /study_materials",
                "GET /study_materials?updated_after=2026-01-02T03:04:05.000000Z",
            ]
        );

        // All subjects are stored, so no request is made even though the server is gone.
        let subjects = app.load_subjects(&client, &[3, 1]).unwrap();
        assert_eq!(
            subjects
                .iter()
                .map(|subject| subject.id)
                .collect::<Vec<_>>(),
            [3, 1]
        );
    }

    #[test]
    fn pages_on_other_servers_are_not_followed() {
        let page = r#"{"data":[],"pages":{"next_url":"http://127.0.0.1.example/subjects"}}"#;
        let (client, server) = mock_server(vec![(200, "", page.to_string())]);
        assert!(client.updated_subjects(None).is_err());
        server.join().unwrap();
    }

    #[test]
    fn reviews_start_with_all_items() {
        let mut app = app_reviewing(WaniKaniClient::new("token".to_string()));
        let mut database = Database::default();
        let subject = |id| serde_json::from_str(&subject_json(id)).unwrap();
        database.merge(vec![subject(1), subject(7)], None);
        app.database = Arc::new(database);
        app.screen = Screen::Menu;
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert_eq!(app.screen, Screen::ReviewQuiz);
        assert_eq!(app.subjects.len(), 2);
    }

    fn type_text(app: &mut TuiApp, text: &str) {
        text.chars()
            .for_each(|character| press(app, KeyCode::Char(character)));
    }

    #[test]
    fn meanings_are_typed_in_latin_letters() {
        let mut app = app_reviewing_two();
        type_text(&mut app, "w輪");
        assert_eq!(app.answer_input, "w");
        assert!(draw(&app, 80, 24).contains("Type the meaning in Latin letters."));
        type_text(&mut app, "あhеel"); // The е is Cyrillic.
        assert_eq!(app.answer_input, "whel");
        assert!(app.answer_hint.is_none());

        for meaning in [
            "Doctor's Office",
            "Eating One’s Fill",
            "Mr. And Mrs.",
            "Résumé",
            "3.3 Square Meters",
            "Letter (Of The Alphabet)",
            "Happy New Year!",
        ] {
            assert!(meaning.chars().all(is_meaning_character), "{meaning}");
        }
    }

    #[test]
    fn readings_are_typed_in_romaji_or_standard_kana() {
        let mut app = app_reviewing_two();
        app.question = Question::Reading;
        type_text(&mut app, "ri 1輪ﾘゐn");
        assert_eq!(app.answer_input, "rin");
        assert!(app.answer_hint.is_none());
        type_text(&mut app, "リン");
        assert_eq!(app.answer_input, "rinリン");
        assert_eq!(to_hiragana("ba-"), "ばー");

        for reading in ["ばつゲーム", "エッフェルとう", "にしヨーロッパ"] {
            assert!(reading.chars().all(is_standard_kana), "{reading}");
        }
    }

    #[test]
    fn romaji_that_is_not_kana_is_not_graded() {
        let mut app = app_reviewing_two();
        app.question = Question::Reading;
        answer(&mut app, "rinq");
        assert!(app.feedback.is_none());
        assert_eq!(app.total_answers, 0);
        assert!(draw(&app, 80, 24).contains("Type the reading in kana."));

        app.answer_hint = None;
        answer(&mut app, "rin");
        assert!(
            app.feedback
                .as_ref()
                .is_some_and(|feedback| feedback.correct)
        );
    }

    #[test]
    fn the_other_reading_of_a_kanji_asks_again_without_grading() {
        for (screen, mode) in [
            (Screen::ReviewQuiz, SessionMode::Reviews),
            (Screen::LessonQuiz, SessionMode::Lessons),
        ] {
            let mut app = app_showing("人", screen);
            app.subjects[0].object = "kanji".to_string();
            let reading = |reading: &str, accepted_answer: bool, kind: &str| Reading {
                reading: reading.to_string(),
                accepted_answer,
                kind: Some(kind.to_string()),
            };
            app.subjects[0].data.readings = vec![
                reading("じん", true, "onyomi"),
                reading("にん", true, "onyomi"),
                reading("ひと", false, "kunyomi"),
            ];
            app.question = Question::Reading;
            app.answer_input = "hito".to_string();
            app.grade_answer(mode);
            assert!(app.feedback.is_none());
            assert_eq!((app.total_answers, app.incorrect_reading_answers), (0, 0));
            assert!(draw(&app, 80, 24).contains("That is the kun'yomi. Type the on'yomi instead."));

            // Typing again clears the hint, and the wanted reading is graded as usual.
            press(&mut app, KeyCode::Backspace);
            assert!(app.answer_hint.is_none());
            app.answer_input = "jin".to_string();
            app.grade_answer(mode);
            assert!(
                app.feedback
                    .as_ref()
                    .is_some_and(|feedback| feedback.correct)
            );
        }
    }

    #[test]
    fn the_users_synonyms_are_accepted() {
        let mut app = app_showing("輪", Screen::ReviewQuiz);
        let answer = |app: &mut TuiApp, typed: &str| {
            app.feedback = None;
            app.question = Question::Meaning;
            app.answer_input = typed.to_string();
            app.grade_answer(SessionMode::Reviews);
            app.feedback
                .as_ref()
                .is_some_and(|feedback| feedback.correct)
        };

        // Synonyms from WaniKani.
        assert!(!answer(&mut app, "single minded"));
        let mut material = StudyMaterial::default();
        material.data.subject_id = 1;
        material.data.meaning_synonyms = vec!["single minded".to_string()];
        app.progress.merge_study_materials(vec![material], None);
        assert!(answer(&mut app, "Single-minded"));

        // A synonym added here counts at once, before it is sent.
        assert!(!answer(&mut app, "rebirth"));
        press(&mut app, KeyCode::Char('s'));
        assert_eq!(
            app.status.as_deref(),
            Some("Synonym added and answer accepted.")
        );
        assert_eq!(
            app.progress.meaning_synonyms(1),
            ["single minded", "rebirth"]
        );
        app.subject_index = 0;
        assert!(answer(&mut app, "rebirth"));
    }

    #[test]
    fn buttons_run_with_the_word_unless_it_is_being_typed() {
        let dir = std::env::temp_dir().join(format!("wkt-app-buttons-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("words");
        let conf = format!(
            "button = alt+j\nsh = echo \"$1\" >> '{0}'\nbutton = j\nsh = echo \"plain $1\" >> '{0}'",
            out.display()
        );
        fs::write(dir.join("look-up.conf"), conf).unwrap();
        let storage = Storage {
            config: Some(dir.clone()),
            ..Storage::default()
        };
        let mut app = TuiApp::new(None, storage);
        assert_eq!(app.buttons.len(), 2);
        let subjects = app_showing("足", Screen::ReviewQuiz).subjects;
        app.subjects = subjects;
        app.screen = Screen::ReviewQuiz;

        // On the menu there is no word.
        app.screen = Screen::Menu;
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT));
        app.screen = Screen::ReviewQuiz;
        // While typing, only keys that cannot be typed are buttons.
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::ALT));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.answer_input, "j");
        assert_eq!(app.status.as_deref(), Some("Alt+j: ran with 足."));
        app.grade_answer(SessionMode::Reviews);
        press(&mut app, KeyCode::Char('j'));

        // The commands run at the same time, so either may write first.
        let expected = ["plain 足", "足"];
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut words = Vec::new();
        while words != expected && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
            let written = fs::read_to_string(&out).unwrap_or_default();
            words = written.lines().map(str::to_string).collect();
            words.sort();
        }
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(words, expected);
    }

    #[test]
    fn the_kanji_reading_of_a_vocabulary_asks_again_without_grading() {
        let mut app = app_showing("足", Screen::ReviewQuiz);
        app.subjects[0].data.readings = vec![Reading {
            reading: "あし".to_string(),
            accepted_answer: true,
            kind: None,
        }];
        let kanji = serde_json::json!({
            "id": 2, "object": "kanji", "data": {
                "slug": "足", "characters": "足",
                "readings": [
                    {"reading": "そく", "primary": true, "accepted_answer": true, "type": "onyomi"},
                    {"reading": "あし", "primary": false, "accepted_answer": false, "type": "kunyomi"}
                ]
            }
        });
        let mut database = Database::default();
        database.merge(vec![serde_json::from_value(kanji).unwrap()], None);
        app.database = Arc::new(database);
        app.question = Question::Reading;

        app.answer_input = "soku".to_string();
        app.grade_answer(SessionMode::Reviews);
        assert!(app.feedback.is_none());
        assert_eq!((app.total_answers, app.incorrect_reading_answers), (0, 0));
        let hint = "That is the kanji's on'yomi. Type the vocabulary reading instead.";
        assert!(draw(&app, 80, 24).contains(hint));

        app.answer_input = "ashi".to_string();
        app.grade_answer(SessionMode::Reviews);
        assert!(
            app.feedback
                .as_ref()
                .is_some_and(|feedback| feedback.correct)
        );
    }

    #[test]
    fn wrong_readings_can_be_accepted_but_not_added_as_synonyms() {
        for (screen, mode) in [
            (Screen::ReviewQuiz, SessionMode::Reviews),
            (Screen::LessonQuiz, SessionMode::Lessons),
        ] {
            let mut app = app_showing("三", screen);
            app.subjects[0].object = "kanji".to_string();
            app.subjects[0].data.readings = vec![Reading {
                reading: "さん".to_string(),
                accepted_answer: true,
                kind: None,
            }];
            app.question = Question::Reading;
            app.answer_input = "sanji".to_string();
            app.grade_answer(mode);
            let drawn = draw(&app, 80, 24);
            assert!(drawn.contains("a: accept"));
            assert!(!drawn.contains("synonym"));

            app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
            assert!(app.feedback.is_some());
            app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
            assert!(app.feedback.is_none());
            assert_eq!((app.correct_answers, app.streak), (1, 1));
            assert_eq!(app.incorrect_reading_answers, 0);
            assert_eq!(app.screen, Screen::Done(mode));
        }
    }

    #[test]
    fn a_small_window_shows_a_detailed_kanji_and_all_feedback() {
        let mut app = app_showing("売", Screen::ReviewQuiz);
        app.subjects[0].object = "radical".to_string();
        let drawn = draw(&app, 50, 29);
        assert!(drawn.contains("Meaning"));
        assert!(drawn.contains("Esc returns"));

        app.answer_input = "wrong".to_string();
        app.grade_answer(SessionMode::Reviews);
        let drawn = draw(&app, 50, 29);
        assert!(drawn.contains("You typed: wrong"));
        assert!(drawn.contains("Correct answer: Reincarnation"));
        assert!(drawn.contains("a: accept"));
        assert!(drawn.contains("s: synonym  d: later "));

        // Long answers cover the kanji instead of being cut off, and messages stay visible.
        app.error = Some("Could not save.".to_string());
        app.feedback.as_mut().unwrap().expected = vec![
            "a rather long meaning".to_string(),
            "another long meaning".to_string(),
            "the last meaning".to_string(),
        ];
        let drawn = draw(&app, 50, 29);
        assert!(drawn.contains("You typed: wrong"));
        assert!(drawn.contains("last meaning"));
        assert!(drawn.contains("Could not save."));
    }
}

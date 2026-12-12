//! Settings in `*.conf` files: whether to study with flashcards, how to draw subjects, the app's
//! keys, and buttons that run a shell command with the subject that is shown.
//!
//! ```text
//! anki = 1
//! font = Hiragino Mincho ProN
//! anki_again = 1, n
//!
//! # Look the word up on Jisho.
//! button = alt+j
//! sh = open "https://jisho.org/search/$1"
//! ```
//!
//! The command runs as `sh -c <sh> wkt <word>`, so the word is `$1`.

use std::fmt::{self, Write as _};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;

use crate::keys::{KeyCode, KeyEvent, KeyModifiers};

use crate::background::Event;

/// What the `*.conf` files set.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Config {
    pub buttons: Vec<Button>,
    /// Show the answer and let the user grade it, like Anki, instead of asking for it to be typed.
    pub anki: bool,
    pub sixel: Sixel,
    /// The font of sixel images, by name or path. `None` is Kuronuri, the pixel font.
    pub font: Option<String>,
    pub keys: Keymap,
}

/// Whether to draw subjects as sixel images.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Sixel {
    /// If the terminal says that it can show them.
    #[default]
    Auto,
    On,
    Off,
}

impl fmt::Display for Sixel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Sixel::Auto => "auto",
            Sixel::On => "1",
            Sixel::Off => "0",
        })
    }
}

/// The name of the font that is built in.
const KURONURI: &str = "kuronuri";

/// What a key does in the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Submit,
    Back,
    Clear,
    Quit,
    Reviews,
    Lessons,
    ExtraStudy,
    Logout,
    RecentLessons,
    RecentMistakes,
    Burned,
    Next,
    Previous,
    Quiz,
    Continue,
    Accept,
    Synonym,
    Later,
    AnkiShow,
    AnkiAgain,
    AnkiGood,
    Debug,
}

use Action::*;

/// The actions that share a screen, where a key can only do one of them.
const SCREENS: [&[Action]; 9] = [
    &[Submit, Back, Clear],
    &[Submit, Back],
    &[Back, Quit, Reviews, Lessons, ExtraStudy, Logout],
    &[Back, Quit, RecentLessons, RecentMistakes, Burned],
    &[Back, Quit, Next, Previous, Quiz],
    &[Continue, Accept, Synonym, Later],
    &[Back, AnkiShow],
    &[Back, AnkiAgain, AnkiGood],
    &[Back, Quit, Continue],
];

impl Action {
    pub const ALL: [Action; 22] = [
        Submit,
        Back,
        Clear,
        Quit,
        Reviews,
        Lessons,
        ExtraStudy,
        Logout,
        RecentLessons,
        RecentMistakes,
        Burned,
        Next,
        Previous,
        Quiz,
        Continue,
        Accept,
        Synonym,
        Later,
        AnkiShow,
        AnkiAgain,
        AnkiGood,
        Debug,
    ];

    /// The setting for its keys.
    pub fn name(self) -> &'static str {
        match self {
            Submit => "submit",
            Back => "back",
            Clear => "clear",
            Quit => "quit",
            Reviews => "reviews",
            Lessons => "lessons",
            ExtraStudy => "extra_study",
            Logout => "logout",
            RecentLessons => "recent_lessons",
            RecentMistakes => "recent_mistakes",
            Burned => "burned",
            Next => "next",
            Previous => "previous",
            Quiz => "quiz",
            Continue => "continue",
            Accept => "accept",
            Synonym => "synonym",
            Later => "later",
            AnkiShow => "anki_show",
            AnkiAgain => "anki_again",
            AnkiGood => "anki_good",
            Debug => "debug",
        }
    }

    fn defaults(self) -> &'static str {
        match self {
            Submit => "Enter",
            Back => "Esc",
            Clear => "Ctrl+U, Delete",
            Quit => "q",
            Reviews => "r",
            Lessons => "l",
            ExtraStudy => "e",
            Logout => "t",
            RecentLessons => "1",
            RecentMistakes => "2",
            Burned => "3",
            Next => "Right, n",
            Previous => "Left, p",
            Quiz => "Enter",
            Continue => "Enter",
            Accept => "a",
            Synonym => "s",
            Later => "d",
            AnkiShow => "Space, Enter",
            AnkiAgain => "1",
            // Like Anki, where 2 to 4 are Hard, Good and Easy.
            AnkiGood => "Space, Enter, 2, 3, 4",
            Debug => "F12",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Submit => "Signs in, starts lessons, or checks an answer.",
            Back => "Returns to the menu. Quits from the login, the menu and the end of a session.",
            Clear => "Clears the token on the login screen.",
            Quit => "Quits from the menu and the end of a session. Leaves lessons and extra study.",
            Reviews => "Starts all available reviews from the menu.",
            Lessons => "Starts lessons from the menu.",
            ExtraStudy => "Opens extra study from the menu.",
            Logout => "Logs out and removes the saved token, from the menu.",
            RecentLessons => "Practices recent lessons in extra study.",
            RecentMistakes => "Practices recent mistakes in extra study.",
            Burned => "Practices burned items in extra study.",
            Next => "Shows the next lesson.",
            Previous => "Shows the previous lesson.",
            Quiz => "Starts the quiz on the lessons.",
            Continue => "Goes on after an answer, and to the menu at the end of a session.",
            Accept => "Accepts a wrong answer for the session.",
            Synonym => "Adds a wrong meaning as a synonym and accepts it.",
            Later => "Discards a wrong answer and asks the item again at the end.",
            AnkiShow => "Shows the answer in Anki mode.",
            AnkiAgain => "Grades the card as not known in Anki mode.",
            AnkiGood => "Grades the card as known in Anki mode.",
            Debug => {
                "Saves what the terminal and the system say about the screen and the picture on it \
                 to a file, to find out why something looks wrong. It works on every screen, so \
                 it should not be a key that is typed."
            }
        }
    }

    fn named(name: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|action| action.name() == name)
    }
}

/// The keys of each action, with at least one each.
#[derive(Debug, Clone, PartialEq)]
pub struct Keymap(Vec<Vec<Key>>);

impl Default for Keymap {
    fn default() -> Self {
        let keys = Action::ALL.map(|action| parse_keys(action.name(), action.defaults()));
        Keymap(keys.into_iter().map(Result::unwrap).collect())
    }
}

impl Keymap {
    pub fn keys(&self, action: Action) -> &[Key] {
        &self.0[action as usize]
    }

    /// Whether `event` is one of the keys of `action`.
    pub fn is(&self, action: Action, event: &KeyEvent) -> bool {
        self.keys(action).iter().any(|key| key.matches(event))
    }

    /// The first key of `action`, for short hints.
    pub fn first(&self, action: Action) -> Key {
        self.keys(action)[0]
    }

    /// All keys of `action`, such as "Right/n".
    pub fn all(&self, action: Action) -> String {
        let names: Vec<String> = self.keys(action).iter().map(Key::to_string).collect();
        names.join("/")
    }

    /// Keys that would do two things on the same screen.
    fn conflicts(&self) -> Vec<String> {
        let mut problems = Vec::new();
        // Debug works on every screen.
        for action in Action::ALL.into_iter().filter(|action| *action != Debug) {
            for key in self.keys(Debug) {
                if self.keys(action).contains(key) {
                    problems.push(format!("{key} is both debug and {}", action.name()));
                }
            }
        }
        for screen in SCREENS {
            for (index, &first) in screen.iter().enumerate() {
                for &second in &screen[index + 1..] {
                    // Both leave the screens they share.
                    if (first, second) == (Back, Quit) {
                        continue;
                    }
                    for key in self.keys(first) {
                        let problem =
                            format!("{key} is both {} and {}", first.name(), second.name());
                        if self.keys(second).contains(key) && !problems.contains(&problem) {
                            problems.push(problem);
                        }
                    }
                }
            }
        }
        problems
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Button {
    pub key: Key,
    pub sh: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    code: KeyCode,
    ctrl: bool,
    alt: bool,
}

/// Keys with names, other than `F1` to `F12`. Only Space can be a button, as the others are the
/// app's own or move the cursor.
const NAMED_KEYS: [(&str, KeyCode); 10] = [
    ("Space", KeyCode::Char(' ')),
    ("Enter", KeyCode::Enter),
    ("Esc", KeyCode::Esc),
    ("Tab", KeyCode::Tab),
    ("Backspace", KeyCode::Backspace),
    ("Delete", KeyCode::Delete),
    ("Left", KeyCode::Left),
    ("Right", KeyCode::Right),
    ("Up", KeyCode::Up),
    ("Down", KeyCode::Down),
];

impl Key {
    /// Reads a button's key.
    fn parse(text: &str) -> Result<Key, String> {
        Self::parse_with(text, false)
    }

    /// Reads a key, which may have any name if `allows_names`.
    fn parse_with(text: &str, allows_names: bool) -> Result<Key, String> {
        let mut key = Key {
            code: KeyCode::F(0),
            ctrl: false,
            alt: false,
        };
        let mut rest = text.trim();
        loop {
            let lower = rest.to_ascii_lowercase();
            if lower.starts_with("ctrl+") && rest.len() > 5 {
                key.ctrl = true;
            } else if lower.starts_with("alt+") && rest.len() > 4 {
                key.alt = true;
            } else {
                break;
            }
            rest = &rest[rest.find('+').unwrap_or(0) + 1..];
        }
        let named = NAMED_KEYS
            .iter()
            .take(if allows_names { NAMED_KEYS.len() } else { 1 })
            .find(|(name, _)| name.eq_ignore_ascii_case(rest));
        let mut characters = rest.chars();
        key.code = match (named, characters.next(), characters.next()) {
            (Some(&(_, code)), _, _) => code,
            (None, Some(character), None) => KeyCode::Char(if key.ctrl {
                character.to_ascii_lowercase()
            } else {
                character
            }),
            _ => match rest.to_ascii_lowercase().strip_prefix('f') {
                Some(number) => match number.parse() {
                    Ok(number @ 1..=12) => KeyCode::F(number),
                    _ => return Err(format!("unknown key \"{text}\"")),
                },
                None => return Err(format!("unknown key \"{text}\"")),
            },
        };
        if key.ctrl && matches!(key.code, KeyCode::Char('c')) {
            return Err("Ctrl+C quits the app".to_string());
        }
        Ok(key)
    }

    /// Whether the key would be typed into an answer, so it only works when nothing is typed.
    pub fn is_typed(&self) -> bool {
        !self.ctrl && !self.alt && matches!(self.code, KeyCode::Char(_))
    }

    pub fn matches(&self, event: &KeyEvent) -> bool {
        let ctrl = event.modifiers.contains(KeyModifiers::CONTROL);
        let alt = event.modifiers.contains(KeyModifiers::ALT);
        let code = match event.code {
            KeyCode::Char(character) if ctrl => KeyCode::Char(character.to_ascii_lowercase()),
            code => code,
        };
        (code, ctrl, alt) == (self.code, self.ctrl, self.alt)
    }
}

impl fmt::Display for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.ctrl {
            formatter.write_str("Ctrl+")?;
        }
        if self.alt {
            formatter.write_str("Alt+")?;
        }
        if let Some((name, _)) = NAMED_KEYS.iter().find(|(_, code)| *code == self.code) {
            return formatter.write_str(name);
        }
        match self.code {
            KeyCode::Char(character) if self.ctrl => {
                write!(formatter, "{}", character.to_ascii_uppercase())
            }
            KeyCode::Char(character) => write!(formatter, "{character}"),
            KeyCode::F(number) => write!(formatter, "F{number}"),
            _ => Ok(()),
        }
    }
}

/// Where the configuration is kept: `$XDG_CONFIG_HOME/wkt`, or `~/.config/wkt`.
pub fn config_dir() -> Option<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
            Some(PathBuf::from(home).join(".config"))
        })?;
    Some(config.join("wkt"))
}

/// Reads the `*.conf` files of `dir`, in the order of their names, so a later file's settings
/// win. Returns what could be read, and what was wrong with the rest.
pub fn load(dir: &Path) -> (Config, Vec<String>) {
    let mut paths: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "conf")
            })
            .collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Default::default(),
        Err(error) => {
            return (
                Config::default(),
                vec![format!("{}: {error}", dir.display())],
            );
        }
    };
    paths.sort();

    let mut config = Config::default();
    let mut problems = Vec::new();
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let parsed = fs::read_to_string(&path)
            .map_err(|error| error.to_string())
            .and_then(|text| parse(&text));
        match parsed {
            Ok(parsed) => {
                for button in parsed.buttons {
                    if config.buttons.iter().any(|known| known.key == button.key) {
                        problems.push(format!("{name}: {} is set more than once", button.key));
                    } else {
                        config.buttons.push(button);
                    }
                }
                config.anki = parsed.anki.unwrap_or(config.anki);
                config.sixel = parsed.sixel.unwrap_or(config.sixel);
                config.font = parsed.font.unwrap_or(config.font);
                for (action, keys) in parsed.keys {
                    config.keys.0[action as usize] = keys;
                }
            }
            Err(error) => problems.push(format!("{name}: {error}")),
        }
    }
    problems.extend(config.keys.conflicts());
    // Buttons that cannot be typed are checked before the app's keys.
    for button in config
        .buttons
        .iter()
        .filter(|button| !button.key.is_typed())
    {
        for action in Action::ALL {
            if config.keys.keys(action).contains(&button.key) {
                problems.push(format!(
                    "{} is both a button and {}, so it is the button",
                    button.key,
                    action.name()
                ));
            }
        }
    }
    (config, problems)
}

/// The settings as they are, in the form of a `.conf` file.
pub fn list(config: &Config) -> String {
    let mut text = String::new();
    let line = |text: &mut String, comment: &str, setting: String| {
        let _ = writeln!(text, "# {comment}\n{setting}\n");
    };
    line(
        &mut text,
        "Shows the answer to grade yourself instead of typing it, like Anki. 1 or 0.",
        format!("anki = {}", u8::from(config.anki)),
    );
    line(
        &mut text,
        "Draws subjects as sixel images, if the terminal can show them. auto, 1 or 0.",
        format!("sixel = {}", config.sixel),
    );
    line(
        &mut text,
        "The font of sixel images: kuronuri (the pixel font), a font's name, such as\n\
         # Noto Serif JP or Hiragino Mincho ProN W6, or the path to a font file.\n\
         # wanikani --lsfonts lists the fonts with Japanese characters.",
        format!("font = {}", config.font.as_deref().unwrap_or(KURONURI)),
    );
    let _ = writeln!(
        text,
        "# Keys, separated by commas: a character, F1 to F12, or Space, Enter, Esc, Tab,\n\
         # Backspace, Delete, Left, Right, Up or Down, with ctrl+ or alt+ in front if you like.\n\
         # Ctrl+C always quits.\n"
    );
    for action in Action::ALL {
        let keys: Vec<String> = config
            .keys
            .keys(action)
            .iter()
            .map(Key::to_string)
            .collect();
        line(
            &mut text,
            action.description(),
            format!("{} = {}", action.name(), keys.join(", ")),
        );
    }
    let _ = writeln!(
        text,
        "# Buttons run a command with the word that is shown. There can be any number of them.\n\
         # button: the key that runs it, like the keys above but without the named keys other\n\
         #   than Space. Characters work only while nothing is typed.\n\
         # sh: the command, after its button. A program gets the word as its last argument, and\n\
         #   a command with shell syntax ($ ; | & < > ( ) `) runs with sh -c, the word as $1.\n"
    );
    if config.buttons.is_empty() {
        let _ = writeln!(
            text,
            "# button = alt+j\n# sh = open \"https://jisho.org/search/$1\""
        );
    } else {
        for button in &config.buttons {
            let _ = writeln!(text, "button = {}\nsh = {}", button.key, button.sh);
        }
    }
    text.trim_end().to_string()
}

/// What one file sets.
#[derive(Debug, Default, PartialEq)]
struct Parsed {
    buttons: Vec<Button>,
    anki: Option<bool>,
    sixel: Option<Sixel>,
    font: Option<Option<String>>,
    keys: Vec<(Action, Vec<Key>)>,
}

/// Reads keys separated by commas or spaces, such as `Space, Enter, 2`.
fn parse_keys(name: &str, text: &str) -> Result<Vec<Key>, String> {
    let keys = text
        .split(|character: char| character == ',' || character.is_whitespace())
        .filter(|key| !key.is_empty())
        .map(|key| Key::parse_with(key, true))
        .collect::<Result<Vec<Key>, String>>()?;
    if keys.is_empty() {
        return Err(format!("{name} has no keys"));
    }
    Ok(keys)
}

fn parse_switch(text: &str) -> Result<bool, String> {
    match text.to_ascii_lowercase().as_str() {
        "1" | "on" | "yes" | "true" => Ok(true),
        "0" | "off" | "no" | "false" => Ok(false),
        _ => Err(format!("expected 1 or 0, not \"{text}\"")),
    }
}

fn parse(text: &str) -> Result<Parsed, String> {
    let mut parsed = Parsed::default();
    let buttons = &mut parsed.buttons;
    let mut current: Option<(Key, Option<String>)> = None;
    let finish = |current: Option<(Key, Option<String>)>, buttons: &mut Vec<Button>| {
        if let Some((key, sh)) = current {
            let sh = sh.ok_or_else(|| format!("button {key} has no sh"))?;
            buttons.push(Button { key, sh });
        }
        Ok::<_, String>(())
    };
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let at = |message: String| format!("line {}: {message}", index + 1);
        let (name, value) = line
            .split_once('=')
            .ok_or_else(|| at("expected \"name = value\"".to_string()))?;
        let value = value.trim();
        match name.trim() {
            "button" => {
                finish(current.take(), buttons)?;
                current = Some((Key::parse(value).map_err(at)?, None));
            }
            "sh" => match &mut current {
                Some((_, sh @ None)) if !value.is_empty() => *sh = Some(value.to_string()),
                Some((_, None)) => return Err(at("sh is empty".to_string())),
                Some((key, Some(_))) => return Err(at(format!("button {key} has two sh"))),
                None => return Err(at("sh comes before a button".to_string())),
            },
            "anki" => parsed.anki = Some(parse_switch(value).map_err(at)?),
            "sixel" if value.eq_ignore_ascii_case("auto") => parsed.sixel = Some(Sixel::Auto),
            "sixel" => {
                let on = parse_switch(value)
                    .map_err(|_| at(format!("expected auto, 1 or 0, not \"{value}\"")))?;
                parsed.sixel = Some(if on { Sixel::On } else { Sixel::Off });
            }
            "font" if value.is_empty() => return Err(at("font is empty".to_string())),
            "font" if value.eq_ignore_ascii_case(KURONURI) => parsed.font = Some(None),
            "font" => parsed.font = Some(Some(value.to_string())),
            other => match Action::named(other) {
                Some(action) => {
                    let keys = parse_keys(other, value).map_err(at)?;
                    parsed.keys.push((action, keys));
                }
                None => return Err(at(format!("unknown setting \"{other}\""))),
            },
        }
    }
    finish(current, buttons)?;
    Ok(parsed)
}

/// The shell command for `sh`. A program with arguments gets the word as its last argument, and
/// anything with shell syntax is left as it is, to use the word as `$1`.
fn command_line(sh: &str) -> String {
    let is_program = !sh.contains([';', '|', '&', '<', '>', '(', ')', '`', '$', '\n']);
    if is_program {
        format!("{} \"$1\"", sh.trim_end())
    } else {
        sh.to_string()
    }
}

/// Runs the button's command with `word` in the background. Its output is not shown, as it would
/// cover the app, but what it writes to stderr is reported if it fails.
pub fn run(button: &Button, word: &str, events: Sender<Event>) -> io::Result<()> {
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(command_line(&button.sh))
        .arg("wkt")
        .arg(word)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let key = button.key;
    thread::spawn(move || {
        let mut stderr = String::new();
        if let Some(mut pipe) = child.stderr.take() {
            let _ = pipe.read_to_string(&mut stderr);
        }
        let status = child.wait();
        let failure = match status {
            Ok(status) if status.success() => return,
            Ok(status) => match stderr.lines().rev().find(|line| !line.trim().is_empty()) {
                Some(line) => format!("{key} failed: {}", line.trim()),
                None => format!("{key} failed: {status}"),
            },
            Err(error) => format!("{key} failed: {error}"),
        };
        let _ = events.send(Event::ButtonFailed(failure));
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn commands_without_the_word_get_it_at_the_end() {
        assert_eq!(command_line("goldendict "), "goldendict \"$1\"");
        let program = "mpv --title \"word audio\"";
        assert_eq!(command_line(program), format!("{program} \"$1\""));
        for script in [
            "open \"https://jisho.org/search/$1\"",
            "echo oops >&2; exit 3",
            "goldendict &",
            "sdcv -n | head",
        ] {
            assert_eq!(command_line(script), script);
        }
    }

    #[test]
    fn programs_run_with_the_word() {
        let dir = std::env::temp_dir().join(format!("wkt-program-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let word = dir.join("足 word");
        let (events, failures) = std::sync::mpsc::channel();
        let button = |sh: &str| Button {
            key: Key::parse("F5").unwrap(),
            sh: sh.to_string(),
        };
        run(&button("touch"), word.to_str().unwrap(), events.clone()).unwrap();
        // Failures are reported with the last line written to stderr.
        run(&button("ls"), "/no/such/file", events).unwrap();
        let failure = failures.recv_timeout(std::time::Duration::from_secs(5));
        let Ok(Event::ButtonFailed(message)) = failure else {
            panic!("the failure was not reported");
        };
        assert!(message.starts_with("F5 failed: "), "{message}");
        assert!(message.contains("/no/such/file"), "{message}");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !word.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(word.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn buttons_are_read_with_their_commands() {
        let text = "
            # Comments and blank lines are skipped.
            button = alt+j
            sh = open \"https://jisho.org/search/$1\"

            button = Ctrl+K
            sh = echo a=b \"$1\" >> ~/words.txt
            button = F5
            sh = say $1
            button = x
            sh = true
        ";
        let buttons = parse(text).unwrap().buttons;
        let keys: Vec<String> = buttons
            .iter()
            .map(|button| button.key.to_string())
            .collect();
        assert_eq!(keys, ["Alt+j", "Ctrl+K", "F5", "x"]);
        assert_eq!(buttons[1].sh, "echo a=b \"$1\" >> ~/words.txt");

        assert!(
            buttons[0]
                .key
                .matches(&key(KeyCode::Char('j'), KeyModifiers::ALT))
        );
        assert!(
            !buttons[0]
                .key
                .matches(&key(KeyCode::Char('j'), KeyModifiers::NONE))
        );
        assert!(
            buttons[1]
                .key
                .matches(&key(KeyCode::Char('k'), KeyModifiers::CONTROL))
        );
        assert!(
            buttons[2]
                .key
                .matches(&key(KeyCode::F(5), KeyModifiers::NONE))
        );
        assert!(
            buttons[3]
                .key
                .matches(&key(KeyCode::Char('x'), KeyModifiers::NONE))
        );
        let typed: Vec<bool> = buttons.iter().map(|button| button.key.is_typed()).collect();
        assert_eq!(typed, [false, false, false, true]);
    }

    #[test]
    fn mistakes_are_reported_with_their_line() {
        for (text, error) in [
            ("sh = ls", "line 1: sh comes before a button"),
            ("button = j", "button j has no sh"),
            ("button = j\nsh = a\nsh = b", "line 3: button j has two sh"),
            ("button = j\nsh =", "line 2: sh is empty"),
            ("button = ctrl+c\nsh = a", "line 1: Ctrl+C quits the app"),
            ("button = enter\nsh = a", "line 1: unknown key \"enter\""),
            ("button = f13\nsh = a", "line 1: unknown key \"f13\""),
            ("key = j", "line 1: unknown setting \"key\""),
            ("button j", "line 1: expected \"name = value\""),
            ("anki = maybe", "line 1: expected 1 or 0, not \"maybe\""),
            (
                "sixel = sometimes",
                "line 1: expected auto, 1 or 0, not \"sometimes\"",
            ),
            ("font =", "line 1: font is empty"),
            ("anki_good = ,", "line 1: anki_good has no keys"),
            ("anki_again = 1 escape", "line 1: unknown key \"escape\""),
            ("button = Esc\nsh = a", "line 1: unknown key \"Esc\""),
        ] {
            assert_eq!(parse(text), Err(error.to_string()), "{text}");
        }
    }

    fn names(keys: &[Key]) -> Vec<String> {
        keys.iter().map(Key::to_string).collect()
    }

    #[test]
    fn keys_are_set_as_lists() {
        let text =
            "anki_show = space\nanki_again = 1, n  F2\nlater = Enter,alt+y\nback = ctrl+alt+Left";
        let parsed = parse(text).unwrap();
        let keys: Vec<(Action, Vec<String>)> = parsed
            .keys
            .iter()
            .map(|(action, keys)| (*action, names(keys)))
            .collect();
        let expected = [
            (AnkiShow, vec!["Space"]),
            (AnkiAgain, vec!["1", "n", "F2"]),
            (Later, vec!["Enter", "Alt+y"]),
            (Back, vec!["Ctrl+Alt+Left"]),
        ];
        let expected: Vec<(Action, Vec<String>)> = expected
            .into_iter()
            .map(|(action, keys)| (action, keys.into_iter().map(String::from).collect()))
            .collect();
        assert_eq!(keys, expected);
        assert!(
            Key::parse_with("enter", true)
                .unwrap()
                .matches(&key(KeyCode::Enter, KeyModifiers::NONE))
        );
        // Every key reads back as it is written.
        for action in Action::ALL {
            let written = names(Keymap::default().keys(action)).join(", ");
            assert_eq!(
                parse_keys("", &written).unwrap(),
                Keymap::default().keys(action)
            );
        }
    }

    #[test]
    fn the_defaults_are_the_usual_keys() {
        let keys = Keymap::default();
        assert_eq!(names(keys.keys(AnkiShow)), ["Space", "Enter"]);
        assert_eq!(
            names(keys.keys(AnkiGood)),
            ["Space", "Enter", "2", "3", "4"]
        );
        assert_eq!(names(keys.keys(Clear)), ["Ctrl+U", "Delete"]);
        assert_eq!(keys.all(Next), "Right/n");
        assert_eq!(keys.first(Previous).to_string(), "Left");
        assert!(keys.is(Clear, &key(KeyCode::Char('U'), KeyModifiers::CONTROL)));
        assert!(!keys.is(Clear, &key(KeyCode::Char('u'), KeyModifiers::NONE)));
        assert!(keys.conflicts().is_empty());
        // Buttons cannot take the app's named keys.
        assert!(Key::parse("enter").is_err());
        assert!(Key::parse("space").is_ok());
    }

    #[test]
    fn keys_that_are_taken_are_reported() {
        let dir = std::env::temp_dir().join(format!("wkt-keys-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.conf"), "anki_again = 2\naccept = s").unwrap();
        fs::write(
            dir.join("b.conf"),
            "anki_again = 3, F5\nbutton = F5\nsh = a",
        )
        .unwrap();
        let (config, problems) = load(&dir);
        fs::remove_dir_all(&dir).unwrap();

        assert_eq!(names(config.keys.keys(AnkiAgain)), ["3", "F5"]);
        assert_eq!(config.keys.keys(AnkiShow), Keymap::default().keys(AnkiShow));
        assert_eq!(
            problems,
            [
                "s is both accept and synonym",
                "3 is both anki_again and anki_good",
                "F5 is both a button and anki_again, so it is the button",
            ]
        );
    }

    #[test]
    fn the_list_can_be_read_back() {
        let mut config = Config {
            anki: true,
            sixel: Sixel::Off,
            font: Some("Noto Serif JP".to_string()),
            ..Config::default()
        };
        config.keys.0[Later as usize] = vec![Key::parse_with("alt+d", true).unwrap()];
        config.buttons.push(Button {
            key: Key::parse("F5").unwrap(),
            sh: "goldendict".to_string(),
        });
        let empty = list(&Config::default());
        assert!(empty.contains("# sh: the command"));
        assert!(empty.contains("# button = alt+j\n# sh = open"));
        assert!(parse(&empty).unwrap().buttons.is_empty());
        let listed = list(&config);
        println!("{listed}");
        assert!(listed.contains("# button: the key"));
        assert!(!listed.contains("# button = alt+j"));
        assert!(listed.contains(
            "# Grades the card as known in Anki mode.\nanki_good = Space, Enter, 2, 3, 4"
        ));
        for action in Action::ALL {
            assert!(listed.contains(&format!("\n{} = ", action.name())));
        }
        let parsed = parse(&listed).unwrap();
        assert_eq!(parsed.anki, Some(true));
        assert_eq!(parsed.sixel, Some(Sixel::Off));
        assert_eq!(parsed.font, Some(config.font.clone()));
        let parsed_empty = parse(&empty).unwrap();
        assert_eq!(parsed_empty.sixel, Some(Sixel::Auto));
        assert_eq!(parsed_empty.font, Some(None));
        assert_eq!(parsed.buttons, config.buttons);
        assert_eq!(parsed.keys.len(), Action::ALL.len());
        assert!(
            parsed
                .keys
                .iter()
                .all(|(action, keys)| keys == config.keys.keys(*action))
        );
    }

    #[test]
    fn buttons_are_loaded_from_conf_files() {
        let dir = std::env::temp_dir().join(format!("wkt-buttons-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.conf"), "button = j\nsh = a\nanki = 0").unwrap();
        fs::write(dir.join("b.conf"), "button = j\nsh = b\nbutton = k\nsh = c").unwrap();
        fs::write(dir.join("c.conf"), "button = l").unwrap();
        fs::write(dir.join("d.conf"), "anki = 1").unwrap();
        fs::write(dir.join("notes.txt"), "not a button\nanki = 0").unwrap();
        let (config, problems) = load(&dir);
        fs::remove_dir_all(&dir).unwrap();

        assert!(config.anki);
        let commands: Vec<&str> = config
            .buttons
            .iter()
            .map(|button| button.sh.as_str())
            .collect();
        assert_eq!(commands, ["a", "c"]);
        assert_eq!(
            problems,
            [
                "b.conf: j is set more than once",
                "c.conf: button l has no sh"
            ]
        );
        assert_eq!(load(&dir.join("missing")), (Config::default(), Vec::new()));
    }

    #[test]
    fn the_word_is_the_first_argument() {
        let dir = std::env::temp_dir().join(format!("wkt-run-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("word");
        let button = Button {
            key: Key::parse("j").unwrap(),
            sh: format!("printf %s \"$1\" > '{}'", out.display()),
        };
        let (sender, events) = std::sync::mpsc::channel();
        run(&button, "足", sender.clone()).unwrap();
        let failing = Button {
            sh: "echo oops >&2; exit 3".to_string(),
            ..button
        };
        run(&failing, "足", sender).unwrap();

        let event = events
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(matches!(event, Event::ButtonFailed(message) if message == "j failed: oops"));
        // The first one has finished as well once the channel is closed.
        assert!(
            events
                .recv_timeout(std::time::Duration::from_secs(5))
                .is_err()
        );
        let word = fs::read_to_string(&out).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(word, "足");
    }
}

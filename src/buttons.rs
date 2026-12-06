//! Settings in `*.conf` files: buttons that run a shell command with the subject that is shown,
//! and whether to study with flashcards instead of typing answers.
//!
//! ```text
//! # Look the word up on Jisho.
//! button = alt+j
//! sh = open "https://jisho.org/search/$1"
//!
//! anki = 1
//! ```
//!
//! The command runs as `sh -c <sh> wkt <word>`, so the word is `$1`.

use std::fmt;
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

impl Key {
    fn parse(text: &str) -> Result<Key, String> {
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
        let mut characters = rest.chars();
        key.code = match (characters.next(), characters.next()) {
            (Some(character), None) => KeyCode::Char(if key.ctrl {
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

/// Reads the `*.conf` files of `dir`, in the order of their names, so a later file's `anki` wins.
/// Returns what could be read, and what was wrong with the rest.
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
            }
            Err(error) => problems.push(format!("{name}: {error}")),
        }
    }
    (config, problems)
}

/// What one file sets.
#[derive(Debug, Default, PartialEq)]
struct Parsed {
    buttons: Vec<Button>,
    anki: Option<bool>,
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
            other => return Err(at(format!("unknown setting \"{other}\""))),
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
        ] {
            assert_eq!(parse(text), Err(error.to_string()), "{text}");
        }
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

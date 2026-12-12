# wanikani-tui

A terminal WaniKani client for lessons and reviews.

## Run

```sh
cargo run
```

The app draws with [tui_ir](https://github.com/evilja/neocrystal/blob/main/src/modules/tui_ir.rs) on ncurses, which needs the ncursesw library (on Debian and Ubuntu, `libncurses-dev`). On Windows it uses PDCurses, which is built along with the app. ncurses learns what the terminal can do from terminfo, so the app also works on terminals like fbterm and the Linux console, where colors fall back to the 8 or 16 the terminal has. Build with `--features dev` to log tui_ir's instructions to `/home/myisha/tui_instructions.log`, as in neocrystal.

The app asks for a WaniKani API v2 token on startup. The token needs permissions to:

- read user information
- read subjects
- read assignments
- read and write study materials
- start assignments
- create reviews

After a successful login, the token is saved locally so you do not need to paste it every time. On Windows it is stored at `%APPDATA%\wanikani-tui\token`. Use `t` from the main menu to log out and remove the saved token.

## Features

- Login screen that prompts for a WaniKani API token
- App-style TUI with framed login, menu, lesson, review, and feedback screens
- Main menu showing available lesson and review counts, a review forecast, your study streak, recent mistakes, today's reviews and your accuracy ([details](#statistics))
- Lesson sessions with subject meanings, readings, and mnemonics
- Review sessions with everything available, saving results as soon as you answer and sending them to WaniKani in the background
- [Buttons](#buttons) that run your own shell commands with the word that is shown
- [Anki mode](#anki-mode) to grade yourself on flashcards instead of typing answers
- [Keys](#keys) that you can change, all listed with `wanikani --lsconf`
- [Extra study](#extra-study) to practice recent lessons, recent mistakes or burned items without changing their SRS stages
- A local copy of all subjects and your progress, so sessions start without downloading anything and work [offline](#offline)
- Romaji-to-kana conversion in reading prompts while typing
- Correct answers shown immediately after wrong answers
- Combos, praise and a progress bar that reward correct answers
- Notifications when a review moves an item up an SRS stage
- Kanji, vocabulary and radicals drawn as pixel art on a color for their type, sized to fit the terminal (uses [Kuronuri](assets/kuronuri/README.md))
- [Sixel images](#sixel-images) of them on terminals that can show them, in Kuronuri or a font you choose

## Offline

After the first sign-in, which needs a connection to download the subjects and your progress, lessons and reviews work without one. The app schedules the next reviews itself with WaniKani's SRS, keeps what you did in `~/.wanikani-tui-progress.json` (`%APPDATA%\wanikani-tui\progress.json` on Windows), and sends it once there is a connection, which it checks every 30 seconds. The menu shows how many changes are unsent.

- New lessons are unlocked by WaniKani, so they appear after the next connection.
- WaniKani has the last word. Late reviews are sent with the time you did them, but if it schedules an item later than the app did, the item's next review is held back until WaniKani accepts it.
- Unsent changes are kept when you log out, and are only sent for the account they were made with.
- Do not run two copies of the app at once, as they would overwrite each other's progress.

## Extra study

Press `e` in the main menu, then choose what to practice:

1. Recent lessons: items you learned in the past 7 days.
2. Recent mistakes: the same items as the menu's recent mistakes.
3. Burned items.

A session has up to 50 of them, in random order. Nothing is sent to WaniKani, except meanings you add as synonyms with `s`. A wrong answer asks the item again at the end of the session.

## Buttons

Buttons run a shell command with the kanji, vocabulary or radical that is shown, such as to look it up or save it to a list. Put them in `*.conf` files in `~/.config/wkt` (or `$XDG_CONFIG_HOME/wkt`):

```ini
# Look the word up on Jisho.
button = alt+j
sh = open "https://jisho.org/search/$1"

button = F5
sh = echo "$1" >> ~/words.txt

# Any program gets the word as its last argument.
button = alt+g
sh = goldendict
```

- `button` starts a button, and `sh` is the command it runs. A file can have several buttons, and lines starting with `#` are skipped.
- `sh` can be any program or shell command. A program with its arguments, such as `goldendict` or `mpv --volume=50`, gets the word as its last argument. A command with shell syntax (`$`, `;`, `|`, `&`, `<`, `>`, parentheses or backquotes) runs as `sh -c '<sh>' wkt <word>`, so the word is `$1` and it goes wherever you put `"$1"`. Radicals without characters use their name. It needs `sh`, so on Windows only with something like Git Bash on the `PATH`.
- Keys are a character, `Space`, `F1` to `F12`, or any of them with `ctrl+` or `alt+` in front, such as `alt+j` or `ctrl+alt+k`.
- Keys with `ctrl+` or `alt+`, and `F1` to `F12`, work while the item is shown, even while typing an answer. Plain characters would be typed, so they work only on the lesson pages and after answering, and never in place of the app's own keys. Some terminals send `ctrl+h`, `ctrl+i`, `ctrl+j` and `ctrl+m` as other keys, so `alt+` is safer.
- What the command prints is hidden, so it does not cover the app. If it fails, the last line it wrote to stderr is shown.
- Buttons are read when the app starts. Problems in the files are shown on the login screen.

## Anki mode

Add this line to a `*.conf` file in `~/.config/wkt` to study with flashcards instead of typing answers, and set it to `0` (or remove it) to type them again:

```ini
anki = 1
```

Each item is one card that asks for its meaning and reading at once. `Space` or `Enter` shows the answer, then grade yourself (these are the default [keys](#keys)):

- `1` (Again): you did not know it. In reviews it counts as a wrong answer, which WaniKani's SRS treats like a single mistake. Lessons and extra study show the card again at the end of the session.
- `Space`, `Enter`, `2`, `3` or `4` (Hard, Good or Easy): you knew it.

They are the `anki_show`, `anki_again` and `anki_good` keys, so you can change them, such as to `anki_again = 1, n`.

Your synonyms are shown with the meanings, and plain-character buttons work at any time, as nothing is typed. If several files set `anki`, the last one by name wins. It is read when the app starts.

## Sixel images

On terminals that can show sixel images, such as foot, WezTerm, iTerm2, Konsole, Windows Terminal (from WSL), mlterm and xterm with `-ti vt340`, subjects are drawn as images instead of with block characters. They take the same room, but have the terminal's own pixels, so they are sharper. The app asks the terminal whether it can show them when it starts. To choose, add these lines to a `*.conf` file in `~/.config/wkt`:

```ini
# auto (the default), 1 to draw images even if the terminal does not say it can, or 0 for blocks.
sixel = auto

# The font of the images.
font = Hiragino Mincho ProN
```

- `font` is `kuronuri` (the default), the name of a font, or the path to a font file (`.ttf`, `.otf`, `.ttc` or `.otc`). Kuronuri is the pixel font of the block characters, drawn larger.
- `wanikani --lsfonts` (or `cargo run -- --lsfonts`) lists the fonts with Japanese characters and their styles. A family's name picks its regular style, and its name with a style picks that one, such as `font = Noto Serif JP Bold`. Fonts are looked for in the system's usual font folders.
- Characters that the font lacks, and radicals without characters, are drawn in Kuronuri.
- The font is only used for images. Problems with it are shown on the login screen, and Kuronuri is used instead.
- The app needs the size of the terminal's cells in pixels, which it asks for or reads from the size of the window. The Windows version does not draw images.
- If an image looks wrong, press `F12` (`debug`) while it is shown and look at `~/.wanikani-tui-debug.txt`, or send it with the problem.

## Statistics

The forecast comes from your assignments, so it includes everything you did on WaniKani's website. Its API does not report past reviews, streaks or mistakes, so the other widgets count what you did in this app, starting with the version that introduced them:

- Study streak: days in a row with at least one review or lesson. Today does not break it until it is over.
- Reviews today: completed reviews, by date in your time zone.
- Correct: reviews without a wrong answer in the past 7 days, and in the 7 days before.
- Recent mistakes: items that had a wrong answer in the past 24 hours.

## Keys

All keys can be changed in the same `*.conf` files as [buttons](#buttons), by setting what a key does to a list of keys separated by commas:

```ini
next = Right, n, j
previous = Left, p, k
anki_again = 1, n
```

`wanikani --lsconf` (or `cargo run -- --lsconf`) lists every setting with what it does and its current value, in a form you can copy into a `.conf` file, and reports problems in the files. Keys are a character, `F1` to `F12`, `Space`, `Enter`, `Esc`, `Tab`, `Backspace`, `Delete`, `Left`, `Right`, `Up` or `Down`, with `ctrl+` or `alt+` in front if you like. A later file wins, and a key that would do two things on one screen is reported on the login screen. A key you set for answering screens should not be a character, or it could not be typed.

The defaults:

- `r` (`reviews`): start all available reviews from the main menu
- `l` (`lessons`): start lessons from the main menu
- `e` (`extra_study`): open extra study from the main menu, then `1`, `2` or `3` (`recent_lessons`, `recent_mistakes`, `burned`) to choose what to practice
- `t` (`logout`): log out and remove the saved token
- `q` (`quit`): quit from the menu and the end of a session, or leave lessons and extra study
- `Right` or `n` (`next`): next item on the lesson study screen
- `Left` or `p` (`previous`): previous item on the lesson study screen
- `Enter` (`quiz`): start the quiz on the lesson study screen
- `Enter` (`submit`): sign in, start lessons, or check an answer
- `Enter` (`continue`): go on after an answer, or to the menu at the end of a session
- `a` (`accept`): accept an incorrect answer for the current session
- `s` (`synonym`): add an incorrect meaning answer as a synonym and accept it
- `d` (`later`): discard an incorrect answer and ask the item again at the end of the session
- In [Anki mode](#anki-mode), `Space` or `Enter` (`anki_show`) shows the answer, then `1` (`anki_again`) grades it as not known and `Space`, `Enter`, `2`, `3` or `4` (`anki_good`) as known
- `Ctrl+U` or `Delete` (`clear`): clear the token field on the login screen
- `Esc` (`back`): return to the menu, or quit from the login, the menu and the end of a session
- `F12` (`debug`): on any screen, save what the system, the terminal and the app say about the screen and the picture on it to `~/.wanikani-tui-debug.txt`, to find out why something looks wrong. It has the terminal's name and settings but not the token

These cannot be changed:

- `Backspace`: delete the last character typed
- `Ctrl+C`: quit after sending; press it again to send the rest next time

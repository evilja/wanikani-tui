//! Fonts on the system, found by name for the `font` setting.
//!
//! Only the tables with the names and characters of a font are read, so that going through the
//! hundreds of fonts in the usual folders is quick.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Characters that a font needs to draw subjects.
const JAPANESE: [char; 3] = ['漢', 'あ', 'ア'];

/// How deep to look in font folders.
const MAX_DEPTH: usize = 8;

/// A font in a file, which may have several.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Face {
    pub path: PathBuf,
    pub index: u32,
    pub family: String,
    pub style: String,
    /// Other names it can be found by, such as its full name and names in other languages.
    names: Vec<String>,
    pub is_japanese: bool,
}

/// Finds a font by its path, its name or its family's name. A family is found as its regular
/// style if it has one.
pub fn find(name: &str) -> Result<(PathBuf, u32), String> {
    let path = expand_home(name);
    if path.is_file() {
        return Ok((path, 0));
    }
    let wanted = normalize(name);
    let faces = scan();
    let by_name = faces
        .iter()
        .find(|face| face.names.iter().any(|name| normalize(name) == wanted));
    let by_family = || {
        let family: Vec<&Face> = faces
            .iter()
            .filter(|face| normalize(&face.family) == wanted)
            .collect();
        family
            .iter()
            .copied()
            .min_by_key(|face| style_rank(&face.style))
    };
    by_name
        .or_else(by_family)
        .map(|face| (face.path.clone(), face.index))
        .ok_or_else(|| format!("no font is named \"{name}\" (wanikani --lsfonts lists them)"))
}

/// The families with Japanese characters, with their styles.
pub fn japanese_families() -> BTreeMap<String, Vec<String>> {
    let mut families: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for face in scan().into_iter().filter(|face| face.is_japanese) {
        // Fonts whose names start with a dot are hidden ones of the system.
        if face.family.starts_with('.') {
            continue;
        }
        let styles = families.entry(face.family).or_default();
        if !styles.contains(&face.style) {
            styles.push(face.style);
        }
    }
    families
}

/// Regular styles first, then those close to it.
fn style_rank(style: &str) -> usize {
    const ORDER: [&str; 7] = ["regular", "w3", "book", "normal", "roman", "medium", "w4"];
    let style = normalize(style);
    ORDER
        .iter()
        .position(|candidate| *candidate == style)
        .unwrap_or(ORDER.len())
}

/// Names are compared without case, spaces, hyphens and underscores.
fn normalize(name: &str) -> String {
    name.chars()
        .filter(|character| !matches!(character, ' ' | '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect()
}

fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home().map_or_else(|| PathBuf::from(path), |home| home.join(rest)),
        None => PathBuf::from(path),
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// The usual font folders of the system.
fn font_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let home = home();
    if cfg!(target_os = "macos") {
        dirs.extend(
            [
                "/System/Library/Fonts",
                "/Library/Fonts",
                // Fonts that macOS downloads when they are needed, such as YuMincho.
                "/System/Library/AssetsV2/com_apple_MobileAsset_Font8",
                "/System/Library/AssetsV2/com_apple_MobileAsset_Font7",
            ]
            .map(PathBuf::from),
        );
        dirs.extend(home.iter().map(|home| home.join("Library/Fonts")));
    } else if cfg!(windows) {
        let windows =
            std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        dirs.push(windows.join("Fonts"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(PathBuf::from(local).join(r"Microsoft\Windows\Fonts"));
        }
    } else {
        dirs.extend(["/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".local/share")));
        dirs.extend(data.map(|data| data.join("fonts")));
        dirs.extend(home.iter().map(|home| home.join(".fonts")));
    }
    dirs
}

fn scan() -> Vec<Face> {
    let mut files = Vec::new();
    for dir in font_dirs() {
        collect_files(&dir, 0, &mut files);
    }
    files.sort();
    files.dedup();
    files
        .iter()
        .flat_map(|path| read_faces(path).unwrap_or_default())
        .collect()
}

fn collect_files(dir: &Path, depth: usize, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth < MAX_DEPTH {
                collect_files(&path, depth + 1, files);
            }
        } else if is_font_file(&path) {
            files.push(path);
        }
    }
}

fn is_font_file(path: &Path) -> bool {
    let extension = path.extension().and_then(|extension| extension.to_str());
    extension.is_some_and(|extension| {
        ["ttf", "otf", "ttc", "otc"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// Reads the names of the fonts in a file, and whether they have Japanese characters.
pub fn read_faces(path: &Path) -> io::Result<Vec<Face>> {
    let mut file = File::open(path)?;
    let tag = read_at(&mut file, 0, 12)?;
    let offsets = if &tag[..4] == b"ttcf" {
        let count = u32_at(&tag, 8).min(256);
        let table = read_at(&mut file, 12, count as usize * 4)?;
        (0..count as usize)
            .map(|index| u32_at(&table, index * 4))
            .collect()
    } else {
        vec![0]
    };
    let mut faces = Vec::new();
    for (index, offset) in offsets.into_iter().enumerate() {
        if let Some(face) = read_face(&mut file, offset)? {
            faces.push(Face {
                path: path.to_path_buf(),
                index: index as u32,
                ..face
            });
        }
    }
    Ok(faces)
}

fn read_face(file: &mut File, offset: u32) -> io::Result<Option<Face>> {
    let header = read_at(file, offset.into(), 12)?;
    let count = u16::from_be_bytes([header[4], header[5]]) as usize;
    let records = read_at(file, u64::from(offset) + 12, count * 16)?;
    let table = |file: &mut File, wanted: &[u8; 4]| -> io::Result<Option<Vec<u8>>> {
        let Some(record) = records.chunks(16).find(|record| &record[..4] == wanted) else {
            return Ok(None);
        };
        let (start, length) = (u32_at(record, 8), u32_at(record, 12));
        read_at(file, start.into(), length as usize).map(Some)
    };
    let (Some(name), Some(cmap)) = (table(file, b"name")?, table(file, b"cmap")?) else {
        return Ok(None);
    };
    let Some(names) = ttf_parser::name::Table::parse(&name) else {
        return Ok(None);
    };
    let is_japanese = ttf_parser::cmap::Table::parse(&cmap).is_some_and(|cmap| {
        JAPANESE.iter().all(|character| {
            cmap.subtables.into_iter().any(|subtable| {
                subtable.is_unicode() && subtable.glyph_index(u32::from(*character)).is_some()
            })
        })
    });

    // Typographic names group all styles of a family, so they are used where there are any.
    let mut by_id: BTreeMap<u16, Vec<(bool, String)>> = BTreeMap::new();
    for record in names.names {
        let Some(text) = record.to_string() else {
            continue;
        };
        let is_english = record.language_id == 0x0409
            || record.platform_id == ttf_parser::PlatformId::Macintosh && record.language_id == 0;
        by_id
            .entry(record.name_id)
            .or_default()
            .push((is_english, text));
    }
    let english = |ids: &[u16]| {
        ids.iter().find_map(|id| {
            let names = by_id.get(id)?;
            let english = names.iter().find(|(is_english, _)| *is_english);
            english.or(names.first()).map(|(_, name)| name.clone())
        })
    };
    let Some(family) = english(&[16, 1]) else {
        return Ok(None);
    };
    let style = english(&[17, 2]).unwrap_or_default();
    let mut names: Vec<String> = [1, 4, 6, 16]
        .iter()
        .flat_map(|id| by_id.get(id).into_iter().flatten())
        .map(|(_, name)| name.clone())
        .collect();
    names.push(format!("{family} {style}"));
    Ok(Some(Face {
        path: PathBuf::new(),
        index: 0,
        family,
        style,
        names,
        is_japanese,
    }))
}

fn read_at(file: &mut File, offset: u64, length: usize) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = vec![0; length];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_compared_loosely() {
        assert_eq!(normalize("Noto Serif-JP_Bold"), "notoserifjpbold");
        assert!(style_rank("Regular") < style_rank("W6"));
        assert!(style_rank("W3") < style_rank("Bold"));
    }

    #[test]
    fn fonts_are_read_by_their_tables() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/bake-font/NotoSerifSC-subset.ttf");
        let faces = read_faces(&path).unwrap();
        assert_eq!(faces.len(), 1);
        assert_eq!(faces[0].family, "Noto Serif SC");
        // The subset only has a few radicals.
        assert!(!faces[0].is_japanese);
        assert_eq!(find(path.to_str().unwrap()), Ok((path, 0)));
        assert!(find("No Such Font Anywhere").is_err());
    }
}

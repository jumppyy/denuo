//! The clips folder: listing, renaming and reading clips for the library
//! window. Plain file work, no Windows calls, so it's easy to test.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct Clip {
    pub name: String,
    pub size: u64,
    /// Milliseconds since 1970, as JavaScript likes it.
    pub modified: u64,
}

/// Every MP4 in the folder, newest first.
pub fn list(dir: &Path) -> Vec<Clip> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut clips: Vec<Clip> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = e.metadata().ok()?;
            if !meta.is_file() || !is_mp4(&name) {
                return None;
            }
            let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
            Some(Clip { name, size: meta.len(), modified })
        })
        .collect();
    clips.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.name.cmp(&a.name)));
    clips
}

fn is_mp4(name: &str) -> bool {
    name.len() > 4 && name.to_ascii_lowercase().ends_with(".mp4")
}

/// Path of a clip, only if `name` is a plain MP4 file name inside the folder.
pub fn path_of(dir: &Path, name: &str) -> Result<PathBuf> {
    ensure!(is_mp4(name) && !name.contains(['/', '\\', ':', '\0']), "not a clip name");
    let path = dir.join(name);
    ensure!(path.is_file(), "that clip no longer exists");
    Ok(path)
}

/// Rename a clip. `new_stem` is the new name without ".mp4".
pub fn rename(dir: &Path, name: &str, new_stem: &str) -> Result<String> {
    let from = path_of(dir, name)?;
    let stem = new_stem.trim().trim_end_matches('.').trim_end();
    if stem.is_empty() {
        bail!("Type a name first.");
    }
    if stem.chars().any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c)) {
        bail!(r#"A name can't contain \ / : * ? " < > |"#);
    }
    ensure!(stem.chars().count() <= 150, "That name is too long.");
    let new_name = format!("{stem}.mp4");
    if new_name == name {
        return Ok(new_name);
    }
    let to = dir.join(&new_name);
    // Changing only upper/lower case points at the same file on Windows.
    if to.exists() && !new_name.eq_ignore_ascii_case(name) {
        bail!("There's already a clip with that name.");
    }
    fs::rename(&from, &to).context("Windows couldn't rename the file")?;
    Ok(new_name)
}

/// Largest piece of a clip sent to the player at a time.
const MAX_CHUNK: u64 = 2 << 20;

/// A piece of a file, as asked for by an HTTP Range header.
pub struct Chunk {
    pub start: u64,
    pub total: u64,
    pub data: Vec<u8>,
}

/// Read the part of `path` named by `range` ("bytes=100-200"). Without a
/// range, reads from the start. None means the range is past the end.
pub fn read_chunk(path: &Path, range: Option<&str>) -> Result<Option<Chunk>> {
    let mut f = File::open(path)?;
    let total = f.metadata()?.len();
    let Some((start, end)) = parse_range(range, total) else { return Ok(None) };
    let len = (end - start + 1).min(MAX_CHUNK);
    f.seek(SeekFrom::Start(start))?;
    let mut data = Vec::with_capacity(len as usize);
    f.take(len).read_to_end(&mut data)?;
    Ok(Some(Chunk { start, total, data }))
}

fn parse_range(range: Option<&str>, total: u64) -> Option<(u64, u64)> {
    let last = total.checked_sub(1)?;
    let Some(spec) = range.and_then(|r| r.trim().strip_prefix("bytes=")) else { return Some((0, last)) };
    let (a, b) = spec.split(',').next()?.trim().split_once('-')?;
    let (start, end) = if a.is_empty() {
        (total.saturating_sub(b.parse().ok()?), last)
    } else {
        (a.parse().ok()?, if b.is_empty() { last } else { b.parse::<u64>().ok()?.min(last) })
    };
    (start <= end).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("denuo-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range(None, 100), Some((0, 99)));
        assert_eq!(parse_range(Some("bytes=0-"), 100), Some((0, 99)));
        assert_eq!(parse_range(Some("bytes=10-19"), 100), Some((10, 19)));
        assert_eq!(parse_range(Some("bytes=90-500"), 100), Some((90, 99)));
        assert_eq!(parse_range(Some("bytes=-10"), 100), Some((90, 99)));
        assert_eq!(parse_range(Some("bytes=100-"), 100), None);
        assert_eq!(parse_range(None, 0), None);
    }

    #[test]
    fn only_clips_inside_the_folder() {
        let d = temp("paths");
        fs::write(d.join("a.mp4"), b"x").unwrap();
        fs::write(d.join("notes.txt"), b"x").unwrap();
        fs::write(d.join("half.mp4.part"), b"x").unwrap();
        assert_eq!(list(&d).len(), 1);
        assert!(path_of(&d, "a.mp4").is_ok());
        for bad in ["../a.mp4", r"..\a.mp4", "C:a.mp4", "notes.txt", "missing.mp4", ".mp4", ""] {
            assert!(path_of(&d, bad).is_err(), "{bad} was accepted");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn renaming() {
        let d = temp("rename");
        fs::write(d.join("a.mp4"), b"a").unwrap();
        fs::write(d.join("b.mp4"), b"b").unwrap();
        assert!(rename(&d, "a.mp4", "b").is_err()); // never overwrites
        assert!(rename(&d, "a.mp4", "x/y").is_err());
        assert!(rename(&d, "a.mp4", "  ").is_err());
        assert_eq!(rename(&d, "a.mp4", " Best ace ").unwrap(), "Best ace.mp4");
        assert_eq!(fs::read(d.join("Best ace.mp4")).unwrap(), b"a");
        assert_eq!(fs::read(d.join("b.mp4")).unwrap(), b"b");
        fs::remove_dir_all(&d).unwrap();
    }
}

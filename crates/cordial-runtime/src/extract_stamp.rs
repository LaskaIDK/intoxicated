//! A stamp recording which APK a directory of extracted files came from.
//!
//! The stamp is the file `.from` in the extracted directory, holding
//!
//! ```text
//! <size in bytes> <mtime in whole seconds> <path as given>
//! ```
//!
//! separated by single spaces with no trailing newline: the output of
//! `stat -c '%s %Y %n' "$apk"`. That is the format existing caches carry, so
//! they stay valid. The extracted files' own mtimes are not used, because zip
//! restores archive timestamps.
//!
//! The stamp doubles as a completion marker: it is written only after an
//! extraction finished, so a missing or different stamp means "extract again".

use std::path::Path;
use std::time::UNIX_EPOCH;

/// Name of the stamp file inside the extracted directory.
pub const STAMP_FILE: &str = ".from";

/// The stamp `apk` should produce right now, or `None` if it cannot be stat'd.
fn stamp_for(apk: &Path) -> Option<String> {
    let meta = std::fs::metadata(apk).ok()?;
    let secs = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(format!("{} {secs} {}", meta.len(), apk.display()))
}

/// Whether `dir` holds a finished extraction of `apk` as it is now. An
/// unstamped directory, or an APK that cannot be stat'd, is not current.
pub fn is_current(dir: &Path, apk: &Path) -> bool {
    let Some(want) = stamp_for(apk) else { return false };
    std::fs::read_to_string(dir.join(STAMP_FILE)).map_or(false, |have| have == want)
}

/// Mark `dir` as a finished extraction of `apk`. Call after the last file.
pub fn write_stamp(dir: &Path, apk: &Path) -> std::io::Result<()> {
    let stamp = stamp_for(apk).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, format!("cannot stat {}", apk.display()))
    })?;
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(STAMP_FILE), stamp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("intoxicated-stamp-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_stamp_matches_stat_output() {
        let dir = scratch("format");
        let apk = dir.join("base.apk");
        std::fs::write(&apk, b"0123456789").unwrap();
        let out = dir.join("out");
        write_stamp(&out, &apk).unwrap();
        let text = std::fs::read_to_string(out.join(STAMP_FILE)).unwrap();
        let fields: Vec<&str> = text.splitn(3, ' ').collect();
        assert_eq!(fields[0], "10");
        assert!(fields[1].parse::<u64>().unwrap() > 1_500_000_000);
        assert_eq!(fields[2], apk.to_str().unwrap());
        assert!(!text.ends_with('\n'));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn current_only_for_the_same_apk_unchanged() {
        let dir = scratch("current");
        let a = dir.join("a.apk");
        let b = dir.join("b.apk");
        std::fs::write(&a, b"same").unwrap();
        std::fs::write(&b, b"same").unwrap();
        let out = dir.join("out");
        assert!(!is_current(&out, &a), "unstamped is not current");
        write_stamp(&out, &a).unwrap();
        assert!(is_current(&out, &a));
        assert!(!is_current(&out, &b), "a different path is a different APK");
        std::fs::write(&a, b"a longer replacement").unwrap();
        assert!(!is_current(&out, &a));
        std::fs::remove_file(&a).unwrap();
        assert!(!is_current(&out, &a));
        assert!(write_stamp(&out, &a).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

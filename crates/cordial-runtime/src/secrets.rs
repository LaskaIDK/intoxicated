//! Where a session is kept: a `0600` file in the profile.
//!
//! [`crate::cookie_jar`] made the client the custodian of a live `.ROBLOSECURITY`,
//! a bearer token that is whole-account access, and [`crate::account`] added
//! the username and user id beside it. Both are kept as plaintext files in the
//! profile directory, which is itself `0700`.
//!
//! The desktop Secret Service backend that used to sit in front of this went
//! with zbus. `CORDIAL_SECRET_STORE`, the name that backend was chosen by, is
//! still read, and the only value it may hold is `file` (or nothing): anything
//! else stops the client with a message rather than quietly keeping a session
//! somewhere the user did not ask for. The name stays because the check is for
//! somebody who set it under that name.
//!
//! **Nothing in this module prints a secret at any verbosity.** Bodies are
//! passed as strings and never formatted into a message; where a length is
//! useful, a length is what is reported.

use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Which of the two stores a body belongs to. The name is the file name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Cookies,
    Identity,
}

impl Kind {
    pub const fn name(self) -> &'static str {
        match self {
            Kind::Cookies => "cookies",
            Kind::Identity => "identity",
        }
    }
}

/// Where this instance keeps a session. One variant now; kept as a type so
/// the call sites say which store they mean.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Store {
    /// A `0600` file in the profile, in plaintext.
    File,
}

/// The setting, as an environment variable.
pub const SETTING: &str = "CORDIAL_SECRET_STORE";

/// Refuse any `CORDIAL_SECRET_STORE` other than `file` or unset.
///
/// `cordial-run` calls this before it reads a session, and exits on an error.
pub fn check_setting() -> Result<(), String> {
    match std::env::var(SETTING).as_deref() {
        Err(_) | Ok("") | Ok("file") => Ok(()),
        Ok(other) => Err(format!(
            "{SETTING}={other:?} is not supported: the session is only ever kept in a 0600 file \
             in the profile. Unset it or set it to \"file\"."
        )),
    }
}

/// The store, announced once per process.
pub fn active() -> Store {
    static ANNOUNCED: std::sync::Once = std::sync::Once::new();
    ANNOUNCED.call_once(|| {
        println!(
            "  [secrets] the session is kept in plaintext at {}",
            crate::profile::active().join(Kind::Cookies.name()).display()
        );
    });
    Store::File
}

/// Read a body back, or `None` for "nothing saved". A missing or unreadable
/// file is a signed-out launch, never a failed one.
pub fn load(store: Store, dir: &Path, kind: Kind) -> Option<String> {
    match store {
        Store::File => std::fs::read_to_string(dir.join(kind.name())).ok(),
    }
}

/// Write a body, replacing what was there.
pub fn save(store: Store, dir: &Path, kind: Kind, body: &str) -> std::io::Result<()> {
    match store {
        Store::File => write_private(dir, kind.name(), body),
    }
}

/// Remove a body. Absent is success.
pub fn erase(store: Store, dir: &Path, kind: Kind) -> std::io::Result<()> {
    match store {
        Store::File => {
            let file = dir.join(kind.name());
            if file.exists() {
                shred(&file)?;
            }
            Ok(())
        }
    }
}

/// Where a session is kept, for a startup line to name.
pub fn where_kept(store: Store, dir: &Path, kind: Kind) -> String {
    match store {
        Store::File => dir.join(kind.name()).display().to_string(),
    }
}

/// Write `dir/name` at `0600` through a temporary and a rename, so a reader
/// sees the old body or the new one and never half a cookie. The mode is set
/// before anything is written.
fn write_private(dir: &Path, name: &str, body: &str) -> std::io::Result<()> {
    let tmp = dir.join(format!("{name}.new"));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    // `mode` applies only when the open creates the file; a leftover temp
    // keeps whatever it had.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    f.write_all(body.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, dir.join(name))
}

/// Overwrite a file with zeros, then unlink it. A floor rather than a
/// guarantee: copy-on-write filesystems and snapshots keep the old blocks.
fn shred(path: &Path) -> std::io::Result<()> {
    let len = std::fs::metadata(path)?.len();
    {
        let mut f = std::fs::OpenOptions::new().write(true).open(path)?;
        let zeros = [0u8; 4096];
        let mut left = len;
        while left > 0 {
            let n = left.min(zeros.len() as u64) as usize;
            f.write_all(&zeros[..n])?;
            left -= n as u64;
        }
        f.sync_all()?;
    }
    std::fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("intoxicated-secrets-test-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn a_stored_body_is_private_and_round_trips() {
        let dir = scratch("roundtrip");
        save(Store::File, &dir, Kind::Cookies, "a=1\n").unwrap();
        save(Store::File, &dir, Kind::Cookies, "a=2\n").unwrap();
        let mode = std::fs::metadata(dir.join("cookies")).unwrap().permissions().mode();
        assert_eq!(mode & 0o177, 0, "a session must not be readable by anyone else");
        assert!(!dir.join("cookies.new").exists(), "the temp file must not survive");
        assert_eq!(load(Store::File, &dir, Kind::Cookies).as_deref(), Some("a=2\n"));
    }

    #[test]
    fn nothing_saved_is_not_a_failure() {
        let dir = scratch("absent");
        assert!(load(Store::File, &dir, Kind::Cookies).is_none());
        assert!(erase(Store::File, &dir, Kind::Identity).is_ok());
    }

    #[test]
    fn erasing_removes_the_file() {
        let dir = scratch("shred");
        save(Store::File, &dir, Kind::Cookies, ".ROBLOSECURITY=fake\n").unwrap();
        erase(Store::File, &dir, Kind::Cookies).unwrap();
        assert!(!dir.join("cookies").exists());
    }
}

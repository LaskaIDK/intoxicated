//! Profiles: which one this instance runs, and where it lives.
//!
//! See [ADR-012](../../../docs/adr/ADR-012-profiles-and-instances.md) for the
//! vocabulary, which matters here. An *instance* is a running Cordial process —
//! a window, which is what Roblox means by the word. A *profile* is the
//! directory this module resolves: one account's Roblox storage, session and
//! flag overrides. An instance runs a profile.
//!
//! **The lock that makes "one instance per profile" true is in
//! [`crate::profile_lock`]**, claimed by `main` in `bin/load.rs` before anything
//! touches the directory. This module decides *which* directory that is.
//!
//! Nothing structurally prevents two Cordial processes opening the same profile.
//! Unlike Fishstrap on Windows there is no singleton mutex to defeat, because
//! each Cordial process is genuinely independent — which is what makes
//! multi-instance nearly free here. That same freedom is the hazard: two
//! instances on one profile are two processes writing one `appData` and one
//! cookie store, and Roblox's storage is not built for it. The failure does not
//! look like "you did something unsupported"; it looks like Cordial corrupting a
//! login.
//!
//! A profile holds configuration as well as storage: the user's `flags.json`
//! and the session (`cookies` and `identity`, both `0600`, see `secrets.rs`).
//! See [ADR-013](../../../docs/adr/ADR-013-per-profile-configuration.md).
//! Only the profile *directory* is decided here; what goes in it is resolved by
//! `flags.rs` and the others, which take the directory rather than looking it
//! up for themselves.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Where profiles live: `$XDG_DATA_HOME/intoxicated/profiles`, else
/// `~/.local/share/intoxicated/profiles`. `INTOXICATED_PROFILE_ROOT` replaces
/// the whole path, which is what the unit tests use.
pub fn root() -> PathBuf {
    if let Some(root) = std::env::var_os("INTOXICATED_PROFILE_ROOT") {
        return PathBuf::from(root);
    }
    data_home().join("intoxicated/profiles")
}

/// `$XDG_DATA_HOME`, else `~/.local/share`.
fn data_home() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME") {
        Some(d) => PathBuf::from(d),
        None => match std::env::var_os("HOME") {
            Some(h) => PathBuf::from(h).join(".local/share"),
            None => std::env::temp_dir(),
        },
    }
}

/// The profile root before the rename, `$XDG_DATA_HOME/cordial/profiles`.
fn renamed_root() -> PathBuf {
    data_home().join("cordial/profiles")
}

/// Move the profiles from the pre-rename root to [`root`], once.
///
/// Runs only when the old root exists and the new one does not, so it never
/// merges two roots or overwrites a profile that is already in use. Only the
/// `profiles` directory moves; the rest of `$XDG_DATA_HOME/cordial` is left
/// where it is. Refuses, and leaves everything in place, while another client
/// holds the lock of any profile under the old root: moving a profile out from
/// under a running client would split its session across two directories.
/// Does nothing when `INTOXICATED_PROFILE_ROOT` names the root explicitly.
pub fn migrate_renamed_root() -> Result<Option<PathBuf>, String> {
    if std::env::var_os("INTOXICATED_PROFILE_ROOT").is_some() {
        return Ok(None);
    }
    migrate_root(&renamed_root(), &root())
}

fn migrate_root(old: &Path, new: &Path) -> Result<Option<PathBuf>, String> {
    if !old.is_dir() || new.exists() {
        return Ok(None);
    }
    // Held until the rename is done. A claim follows the open file, so it
    // stays valid when its directory moves.
    let mut held = Vec::new();
    for entry in std::fs::read_dir(old).map_err(|e| format!("{}: {e}", old.display()))? {
        let Ok(entry) = entry else { continue };
        let dir = entry.path();
        if !dir.join(".lock").is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        match crate::profile_lock::claim(&name, &dir) {
            Ok(claim) => held.push(claim),
            Err(e) => {
                return Err(format!(
                    "the profiles in {} have to move to {}, but {e}",
                    old.display(),
                    new.display()
                ))
            }
        }
    }
    if let Some(parent) = new.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    match std::fs::rename(old, new) {
        Ok(()) => {
            println!("  profiles: moved {} to {}", old.display(), new.display());
            Ok(Some(new.to_path_buf()))
        }
        // A cross-device rename is the plausible failure. The old root is
        // untouched, and starting on an empty new one would read as a logout.
        Err(e) => Err(format!(
            "could not move the profiles in {} to {} ({e}); move the directory by hand",
            old.display(),
            new.display()
        )),
    }
}

/// The profile an instance runs when it was told nothing else.
///
/// Not arbitrary: `migrate_legacy_layout` lands pre-existing storage here, so
/// picking any other name would present as being logged out.
pub const DEFAULT_NAME: &str = "default";

/// The profile this instance is running, once something has said which.
///
/// One process runs one profile for its whole life — that is ADR-012's
/// definition of an instance, and the `flock`
/// [`crate::profile_lock::claim`] takes in `main` is what makes
/// it true rather than a convention — so this is a fact about the process and
/// is recorded once as one.
static ACTIVE: OnceLock<PathBuf> = OnceLock::new();

/// Record which profile this instance runs.
///
/// **The profile arrives as a command-line argument, and everything else lives
/// underneath it.** Flag overrides and the session are resolved from this one
/// directory, so a second argument naming either would be a second source of truth for something already decided.
/// Settings in particular must not be passed in on the command line: they are
/// read from the profile while the client runs, and the `DFFlag`/`DFInt`/
/// `DFString` families exist precisely so that a value can change mid-session
/// (ADR-005). An argument is fixed at exec and could never express that.
///
/// Refuses a second, different answer rather than taking it. Changing profile
/// under a running engine would mean two `appData` directories in one session,
/// which is the corruption ADR-012's lock exists to prevent — arriving by a
/// different door.
pub fn set_active(dir: PathBuf) -> Result<(), String> {
    // Created and tightened here because this runs first: `parse()` resolves
    // `--profile` before `main` claims anything, and `create_dir_all` alone
    // would leave the umask's `0755` on a directory that holds a session token
    // (see `cookies.rs` and ADR-012).
    let _ = std::fs::create_dir_all(&dir);
    restrict_to_owner(&dir);
    match ACTIVE.set(dir.clone()) {
        Ok(()) => Ok(()),
        Err(_) if ACTIVE.get() == Some(&dir) => Ok(()),
        Err(_) => Err(format!(
            "this instance already runs {}; a profile cannot be changed while the client is up",
            ACTIVE.get().expect("set failed, so it is set").display()
        )),
    }
}

/// The profile directory everything else in this process hangs off.
///
/// Falls back to [`DEFAULT_NAME`] for a `cordial-run` started by hand, which
/// has been told no profile and must not therefore write somewhere new — that
/// would look exactly like being logged out.
pub fn active() -> PathBuf {
    ACTIVE.get().cloned().unwrap_or_else(|| root().join(DEFAULT_NAME))
}

/// A profile name that cannot escape the profile root.
///
/// Names reach this from a command line and, later, from the launcher's own UI,
/// so `../` and absolute paths are refused rather than sanitised — quietly
/// rewriting a name would mean the profile a user selected is not the one they
/// get. Same reasoning as the zip-slip defence in `android::asset`.
///
/// ASCII letters, digits, `-` and `_`, at most 64 of them.
pub fn is_valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The directory for profile `name`, refusing a name that is not valid.
pub fn dir(name: &str) -> Result<PathBuf, String> {
    if is_valid_name(name) {
        Ok(root().join(name))
    } else {
        Err(format!("{name:?} is not a usable profile name; use letters, digits, - and _"))
    }
}

/// Make a profile directory readable only by its owner.
///
/// The profile holds a live session, so `create_dir_all` applying the process
/// umask — `0755` on a normal desktop — would let any other account on the
/// machine take it.
///
/// The engine keeps its cookies in memory and expects the Java side of the app
/// to persist them, so Cordial reads the jar out of the engine and writes it
/// here: it *is* the custodian of a session token. See `cookies.rs` and ADR-012.
///
/// This mode still matters: the profile holds `flags.json`, Roblox's own
/// `appData` and the `0600` session store.
///
/// Best-effort: a filesystem without Unix permissions is not a reason to refuse
/// to launch, and the failure is reported by the launch continuing rather than
/// by a panic.
fn restrict_to_owner(path: &Path) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.mode() & 0o077 != 0 {
            perms.set_mode(0o700);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

/// Move a pre-ADR-012 layout into place, once.
///
/// Storage used to live at `cordial/instances/default/run`, which named a window
/// and contained a login. Renaming without moving would present as being logged
/// out for no reason, which is the class of failure this project keeps a list
/// of, so the directory is moved rather than abandoned.
///
/// Runs only when the old path exists and the new one does not, so it cannot
/// clobber a profile someone has already used.

pub fn migrate_legacy_layout() -> Option<PathBuf> {
    let legacy = data_home().join("cordial/instances/default");
    let target = root().join("default");
    if !legacy.is_dir() || target.exists() {
        return None;
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).ok()?;
    }
    match std::fs::rename(&legacy, &target) {
        Ok(()) => {
            // The legacy directory was created with the old umask, so tighten it
            // on the way in rather than inheriting a world-readable cookie.
            restrict_to_owner(&target);
            println!(
                "  profiles: moved {} to {} (ADR-012)",
                legacy.display(),
                target.display()
            );
            Some(target)
        }
        // A cross-device rename is the one plausible failure. Leaving the old
        // directory in place and saying so beats a half-copied login.
        Err(e) => {
            println!(
                "  profiles: could not move {} to {} ({e}); the old location is untouched",
                legacy.display(),
                target.display()
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// `INTOXICATED_PROFILE_ROOT` is process-wide and cargo runs tests in parallel
    /// threads of one process, so two tests pointing it at different scratch
    /// directories will interleave and read each other's. They passed anyway on
    /// the first run, which is exactly how a one-in-three flake gets committed —
    /// this project already has one of those in its history. Serialised instead.
    static ENV: Mutex<()> = Mutex::new(());

    fn scratch(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let p = std::env::temp_dir().join(format!("intoxicated-profile-test-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        std::env::set_var("INTOXICATED_PROFILE_ROOT", &p);
        (p, guard)
    }

    #[test]
    fn a_name_cannot_escape_the_profile_root() {
        // A profile name reaches this from a command line and from the
        // launcher's UI. Sanitising rather than refusing would mean the profile
        // someone selected is not the one they get.
        assert!(!is_valid_name("../../etc"));
        assert!(!is_valid_name("/absolute"));
        assert!(!is_valid_name("has/slash"));
        assert!(!is_valid_name(""));
        assert!(is_valid_name("default"));
        assert!(is_valid_name("alt_account-2"));
    }

    // The lock's own tests live with the lock, in `profile_lock.rs`.

    #[test]
    fn the_active_profile_is_decided_once_and_defaults_to_the_migrated_one() {
        // One test rather than three, because `ACTIVE` is a `OnceLock` and the
        // fallback can only be observed before anything has set it. Written as
        // a sequence for that reason, not for brevity.
        let (_root, _g) = scratch("active");
        assert_eq!(
            active(),
            root().join(DEFAULT_NAME),
            "a client told nothing must use the profile the migration lands storage in, \
             or a hand-started run presents as being logged out"
        );

        let chosen = dir("alt_account").unwrap();
        set_active(chosen.clone()).unwrap();
        assert_eq!(active(), chosen);

        // And the directory it just made is `0700`. Asserted here rather than
        // in a test of its own because `ACTIVE` is a `OnceLock`: a second test
        // calling `set_active` would be refused by whichever ran first, and a
        // test that passes because of test ordering is worse than no test.
        // `create_dir_all` applies the umask, which on a normal desktop gives
        // `0755`, so another account could read the flag overrides, Roblox's
        // own appData and the session store. This is the door a hand-run
        // `cordial-run --profile <name>` comes through, and it has to hold
        // whether or not the lock is taken afterwards.
        let mode = std::fs::metadata(&chosen).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "profile must not be group- or world-accessible");

        // Saying yes to the same answer twice is not a conflict; the launcher
        // and the client both resolving the same argument is ordinary.
        assert!(set_active(chosen.clone()).is_ok());

        // A different answer is. Two profiles in one session means two appData
        // directories, which is the corruption the lock exists to prevent
        // arriving by another door.
        let refused = set_active(dir("main").unwrap());
        assert!(refused.is_err(), "a second, different profile must be refused");
        assert_eq!(active(), chosen, "and the first answer must still stand");
    }

    fn migration_scratch(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("intoxicated-rename-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let old = base.join("cordial/profiles");
        let new = base.join("intoxicated/profiles");
        std::fs::create_dir_all(old.join("default")).unwrap();
        std::fs::write(old.join("default/cookies"), b"session").unwrap();
        std::fs::write(old.join("default/.lock"), b"").unwrap();
        (base, old, new)
    }

    #[test]
    fn the_old_root_moves_once_and_never_over_a_new_one() {
        let (base, old, new) = migration_scratch("once");
        assert_eq!(migrate_root(&old, &new).unwrap(), Some(new.clone()));
        assert!(!old.exists(), "the old root must be gone after the move");
        assert_eq!(std::fs::read(new.join("default/cookies")).unwrap(), b"session");
        // Nothing left to move, so the second launch does nothing.
        assert_eq!(migrate_root(&old, &new).unwrap(), None);
        // An old root that reappears beside a new one is left alone.
        std::fs::create_dir_all(old.join("default")).unwrap();
        std::fs::write(old.join("default/cookies"), b"stale").unwrap();
        assert_eq!(migrate_root(&old, &new).unwrap(), None);
        assert_eq!(std::fs::read(new.join("default/cookies")).unwrap(), b"session");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_profile_open_in_another_client_is_not_moved() {
        let (base, old, new) = migration_scratch("busy");
        // lockf(1) holds an flock on the file, as a running client does.
        let Ok(mut child) = std::process::Command::new("lockf")
            .arg("-k")
            .arg(old.join("default/.lock"))
            .args(["sleep", "30"])
            .spawn()
        else {
            eprintln!("skipping: no lockf(1)");
            return;
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let refused = loop {
            match crate::profile_lock::claim("default", &old.join("default")) {
                Err(_) => break true,
                Ok(c) if std::time::Instant::now() < deadline => {
                    drop(c);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Ok(_) => break false,
            }
        };
        let outcome = migrate_root(&old, &new);
        let _ = child.kill();
        let _ = child.wait();
        assert!(refused, "lockf never took the lock");
        let err = outcome.expect_err("a held profile must stop the move");
        assert!(err.contains("already open"), "{err}");
        assert!(old.join("default/cookies").is_file() && !new.exists(), "nothing may move");
        let _ = std::fs::remove_dir_all(&base);
    }
}

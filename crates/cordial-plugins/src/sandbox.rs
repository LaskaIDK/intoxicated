//! Finding the plugin interpreter, and saying plainly what confines it.
//!
//! ## There is no OS-level sandbox here
//!
//! **A plugin's Deno process runs with the user's own permissions.** This
//! module used to wrap it in `bwrap`, which is built on Linux namespaces and
//! has no FreeBSD port, so on this project's only platform that branch could
//! never be taken: every plugin on every install already ran as
//! [`NO_OS_SANDBOX`] describes. The `bwrap` code is gone rather than left
//! behind as a path that probes, fails and falls back, because a fallback
//! nobody can reach is a fallback nobody notices is the only thing that runs.
//! Nothing replaces it; a FreeBSD equivalent (Capsicum, a jail) would be a
//! design of its own, and [ADR-018] records that there is none today.
//!
//! What does confine a plugin is real and is the same two layers as before:
//! Deno is started with **no permissions at all** -- no `--allow-*` flag of any
//! kind, so no file, network, environment or subprocess access, and
//! `--no-prompt` so an attempt fails instead of asking -- and everything the
//! plugin wants done goes through the broker ([ADR-007]). A Deno escape lands
//! on the host as the user, and that is the sentence to reason from.
//!
//! ## The interpreter is the host's, and native
//!
//! **Intoxicated downloads no interpreter.** It used to fetch Deno's Linux
//! build when `PATH` had none, and on FreeBSD that is a Linux binary which only
//! runs under the linuxulator, which this project does not use and which is
//! broken anyway without `linux.ko`. `pkg install deno` (`www/deno`) puts a
//! native one at `/usr/local/bin/deno`; [`find_deno`] looks there and on
//! `PATH`, asks it `--version`, and otherwise says how to install it.
//!
//! [ADR-007]: ../../../docs/adr/ADR-007-host-resources-are-brokered.md
//! [ADR-018]: ../../../docs/adr/ADR-018-plugin-sub-sandboxing.md

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What confines a plugin on this platform, in the words a person reads.
///
/// Printed at every spawn and shown wherever a plugin is installed, because
/// the answer to "was this plugin isolated" has to be somewhere a user can see
/// it rather than inferred from what the code used to do on Linux. It says
/// what is still true as well as what is missing: "no OS sandbox" alone reads
/// as "no limits", and the Deno process does still hold no permissions.
pub const NO_OS_SANDBOX: &str = "There is no OS-level sandbox on FreeBSD. A plugin runs with your \
     user's permissions, limited only by Deno's own permission checks (it is started with no \
     --allow flags, so no file, network, environment or subprocess access) and by what \
     Intoxicated agrees to do for it.";

/// The short form of [`NO_OS_SANDBOX`] for the spawn log line.
pub const DESCRIBE: &str = "no OS sandbox on FreeBSD; Deno permissions (none granted) + broker";

/// Where `pkg install deno` puts the interpreter.
///
/// Looked at after `PATH`, because the environment Intoxicated is started with
/// is not always a login shell's: a desktop session or a service can hand it a
/// `PATH` without `/usr/local/bin`, and a correctly installed `deno` would
/// then be reported missing.
pub const FREEBSD_DENO: &str = "/usr/local/bin/deno";

/// The one remedy for a missing interpreter, worded once so every surface
/// that reports it (Settings, the spawn error, health records) says the same.
pub const INSTALL_HINT: &str = "install it with `pkg install deno`";

/// A `deno` that was found and answered `--version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deno {
    pub path: PathBuf,
    /// The version it reported, as `2.1.4`. Recorded for the log and not
    /// checked against a floor: nothing in this tree states a minimum Deno
    /// version, and the `2.9.6` the removed Linux download pinned was the
    /// build it fetched, not a requirement plugins were written against.
    pub version: String,
}

/// Find the native interpreter: `PATH` first, then [`FREEBSD_DENO`].
///
/// The error is a sentence for a person, ending in [`INSTALL_HINT`].
pub fn find_deno() -> Result<Deno, String> {
    find_deno_in(std::env::var_os("PATH").as_deref(), Path::new(FREEBSD_DENO))
}

/// [`find_deno`] with its two inputs passed in, so a test can point it at a
/// directory of its own without touching the process `PATH`, which every
/// other test in the crate shares.
///
/// **Every candidate is asked `--version`, not merely found.** A file named
/// `deno` is not an interpreter: the one most likely to be sitting in a
/// user's `~/.deno/bin` is the Linux build Deno's own install script fetches,
/// which cannot run here. So a candidate that is not a FreeBSD binary, or that
/// does not answer, is passed over for the next one, and only when none works
/// is the first refusal reported -- the reason somebody needs is "the deno you
/// have is the wrong one", not "deno is missing" when it plainly is not.
pub fn find_deno_in(path: Option<&OsStr>, fallback: &Path) -> Result<Deno, String> {
    let mut candidates: Vec<PathBuf> = path
        .map(|p| std::env::split_paths(p).map(|d| d.join("deno")).collect())
        .unwrap_or_default();
    candidates.push(fallback.to_path_buf());

    let mut first_refusal = None;
    for candidate in candidates.iter().filter(|c| c.is_file()) {
        match probe(candidate) {
            Ok(version) => return Ok(Deno { path: candidate.clone(), version }),
            Err(why) => {
                first_refusal.get_or_insert(why);
            }
        }
    }
    Err(first_refusal.unwrap_or_else(|| {
        format!("Deno is not installed. Plugins are Deno programs; {INSTALL_HINT}.")
    }))
}

/// Whether a usable `deno` can be found at all.
///
/// **Checked before spawning, because otherwise the failure is invisible.**
/// Measured on 2026-09-02 with `deno` off `PATH`: three plugins were reported
/// started, no `plugin.log` was created and no health file was written, so
/// Settings showed nothing wrong either. That is the same defect as a stub
/// returning success, and it is why this is a check rather than a comment.
pub fn interpreter_present() -> bool {
    find_deno().is_ok()
}

/// Ask a candidate what it is.
///
/// **The ELF header is read before anything is executed.** A Linux `deno`
/// would otherwise be started to find out, and starting a Linux binary is the
/// thing this project does not do: with `linux.ko` loaded it would run under
/// the linuxulator, and without it the exec fails with an error that names
/// nothing useful. FreeBSD's toolchain stamps `EI_OSABI` with
/// `ELFOSABI_FREEBSD` (9) -- all 1,493 ELF files in `/usr/bin` and
/// `/usr/local/bin` on the machine this was written on carry it, and both
/// Linux binaries under `/compat/linux` that were checked carry 0. A file that
/// is not ELF at all (a shell wrapper) is left to the exec to judge.
fn probe(candidate: &Path) -> Result<String, String> {
    if let Some(abi) = elf_osabi(candidate) {
        if abi != ELFOSABI_FREEBSD {
            return Err(format!(
                "{} is not a FreeBSD build of Deno (it looks like a Linux binary); {INSTALL_HINT}.",
                candidate.display()
            ));
        }
    }
    let out = Command::new(candidate)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{} could not be run ({e}); {INSTALL_HINT}.", candidate.display()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    match parse_version(&text) {
        Some(v) if out.status.success() => Ok(v),
        _ => Err(format!(
            "{} did not answer `--version` the way Deno does; {INSTALL_HINT}.",
            candidate.display()
        )),
    }
}

const ELFOSABI_FREEBSD: u8 = 9;

/// `EI_OSABI` of an ELF file, or `None` when the file is not ELF.
fn elf_osabi(path: &Path) -> Option<u8> {
    use std::io::Read;
    let mut head = [0u8; 8];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    (head[..4] == *b"\x7fELF").then_some(head[7])
}

/// The version out of `deno --version`, whose first line is
/// `deno 2.1.4 (stable, release, x86_64-unknown-freebsd)`.
fn parse_version(text: &str) -> Option<String> {
    let first = text.lines().next()?;
    let version = first.strip_prefix("deno ")?.split_whitespace().next()?;
    version.chars().next().filter(char::is_ascii_digit)?;
    Some(version.to_string())
}

/// Build the command that runs `entry` under `deno`, optionally reloading it
/// as it changes.
///
/// No `--allow-*` flag, ever, and a test below fails if one appears: with no
/// OS layer under it, Deno's permission system is the only thing between a
/// plugin and the user's files, so a granted permission here is a hole in the
/// one wall there is.
///
/// **`reload` is Deno's own `--watch`, not a watcher of Cordial's.** Deno
/// already restarts the module when its files change; writing a second one
/// here would mean a thread, a poll interval, and a restart path to get wrong.
/// `--watch` rather than `--watch-hmr` because a plugin is a stdio process
/// whose whole contract is the handshake it performs on startup, so re-running
/// it is the correct reload.
///
/// `--no-clear-screen` because Deno otherwise wipes the terminal Cordial is
/// logging to on every reload, taking the client's own output with it.
///
/// Only set for unpacked plugins in Developer mode -- see
/// `manifest::unpacked_dirs`. An installed plugin does not change under a
/// running client, so watching one is a thread doing nothing.
///
/// `process_group(0)` because `Plugin::kill` signals the group (the negative
/// pid). `bwrap --new-session` used to make the plugin a group leader; without
/// a group of its own that signal finds nothing and only the direct kill of
/// the one pid lands, so anything else in the plugin's process tree would
/// outlive it.
pub fn command(deno: &Path, entry: &Path, reload: bool) -> Command {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(deno);
    c.args(["run", "--no-prompt", "--quiet"]);
    if reload {
        c.args(["--watch", "--no-clear-screen"]);
    }
    c.arg(entry);
    c.process_group(0);
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cordial-deno-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Written by a child `sh` rather than `std::fs::write`, because the
    /// first version failed one run in the full suite with `Text file busy`:
    /// another test thread forked while this process still held the script
    /// open for writing, the forked child inherited that descriptor until its
    /// own exec, and the kernel refused to execute a file open for writing. A
    /// descriptor that only ever exists in a short-lived child cannot be
    /// inherited by anybody else's fork.
    fn fake_deno(dir: &Path, script: &str) -> PathBuf {
        let path = dir.join("deno");
        let ok = Command::new("/bin/sh")
            .args(["-c", "printf '%s' \"$1\" > \"$2\" && chmod 755 \"$2\"", "sh", script])
            .arg(&path)
            .status()
            .unwrap()
            .success();
        assert!(ok, "could not write {}", path.display());
        path
    }

    /// Nothing on `PATH` and nothing at the fallback is "not installed", and
    /// the message says how to fix it rather than only what is wrong.
    #[test]
    fn no_deno_anywhere_says_to_install_it_with_pkg() {
        let dir = scratch("none");
        let err = find_deno_in(Some(dir.as_os_str()), &dir.join("missing/deno"))
            .expect_err("an empty directory has no interpreter");
        assert!(err.contains("not installed"), "{err}");
        assert!(err.contains("pkg install deno"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `deno` on `PATH` that answers `--version` is found, with its version.
    #[test]
    fn a_working_deno_on_path_is_found_with_its_version() {
        let dir = scratch("path");
        let fake = fake_deno(
            &dir,
            "#!/bin/sh\necho 'deno 2.1.4 (stable, release, x86_64-unknown-freebsd)'\n",
        );
        let got = find_deno_in(Some(dir.as_os_str()), Path::new("/nonexistent/deno")).unwrap();
        assert_eq!(got, Deno { path: fake, version: "2.1.4".into() });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **`/usr/local/bin/deno` is found when `PATH` lacks it.** A desktop
    /// session can start the client with a `PATH` that has no
    /// `/usr/local/bin`, and a `pkg`-installed interpreter would otherwise be
    /// reported missing.
    #[test]
    fn the_pkg_location_is_found_when_path_has_none() {
        let empty = scratch("emptypath");
        let pkg = scratch("pkgdir");
        let fake = fake_deno(&pkg, "#!/bin/sh\necho 'deno 2.0.0 (stable)'\n");
        let got = find_deno_in(Some(empty.as_os_str()), &fake).unwrap();
        assert_eq!(got.path, fake);
        assert_eq!(got.version, "2.0.0");
        let got = find_deno_in(None, &fake).unwrap();
        assert_eq!(got.path, fake);
        let _ = std::fs::remove_dir_all(&empty);
        let _ = std::fs::remove_dir_all(&pkg);
    }

    /// **A Linux `deno` is refused without being executed**, and a working
    /// native one later in the search still wins. The script below would
    /// print a version if it ran; it carries a Linux ELF header so it never
    /// should, and the refusal names the real problem rather than "missing".
    #[test]
    fn a_linux_build_is_passed_over_and_never_run() {
        let linux = scratch("linux");
        let mut header = b"\x7fELF\x02\x01\x01\x00".to_vec();
        header.extend_from_slice(b"\n#!/bin/sh\necho 'deno 9.9.9'\n");
        std::fs::write(linux.join("deno"), &header).unwrap();
        let err = find_deno_in(Some(linux.as_os_str()), Path::new("/nonexistent/deno"))
            .expect_err("a Linux ELF is not a usable interpreter here");
        assert!(err.contains("not a FreeBSD build"), "{err}");
        assert!(err.contains("pkg install deno"), "{err}");

        let native = scratch("native");
        let fake = fake_deno(&native, "#!/bin/sh\necho 'deno 2.2.0 (stable)'\n");
        let got = find_deno_in(Some(linux.as_os_str()), &fake).unwrap();
        assert_eq!(got.path, fake, "the native one after it must still be found");
        let _ = std::fs::remove_dir_all(&linux);
        let _ = std::fs::remove_dir_all(&native);
    }

    /// A file named `deno` that is not Deno is not an interpreter.
    #[test]
    fn something_that_does_not_answer_like_deno_is_refused() {
        let dir = scratch("liar");
        fake_deno(&dir, "#!/bin/sh\necho 'hello'\n");
        let err = find_deno_in(Some(dir.as_os_str()), Path::new("/nonexistent/deno")).unwrap_err();
        assert!(err.contains("--version"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_version_line_is_parsed() {
        assert_eq!(
            parse_version("deno 2.1.4 (stable, release, x86_64-unknown-freebsd)\nv8 13.0\n"),
            Some("2.1.4".into())
        );
        assert_eq!(parse_version("deno 1.46.3\n"), Some("1.46.3".into()));
        assert_eq!(parse_version("node v20.0.0\n"), None);
        assert_eq!(parse_version("deno (no version)\n"), None);
        assert_eq!(parse_version(""), None);
    }

    /// The real interpreter on this host, when there is one. Prints the
    /// answer either way, so a run of the suite says which case it covered.
    #[test]
    fn the_host_answer_is_consistent() {
        match find_deno() {
            Ok(d) => {
                eprintln!("deno {} at {}", d.version, d.path.display());
                assert!(interpreter_present());
            }
            Err(why) => {
                eprintln!("no deno here: {why}");
                assert!(why.contains("pkg install deno"), "{why}");
                assert!(!interpreter_present());
            }
        }
    }

    /// The user-facing sentence must say both halves: that there is no OS
    /// sandbox, and what still limits a plugin. Either alone misleads.
    #[test]
    fn the_isolation_note_says_what_is_missing_and_what_is_still_true() {
        for text in [NO_OS_SANDBOX, DESCRIBE] {
            assert!(text.contains("no OS") || text.contains("no OS-level"), "{text}");
            assert!(text.contains("Deno"), "{text}");
        }
        assert!(NO_OS_SANDBOX.contains("your user's permissions"), "{NO_OS_SANDBOX}");
        assert!(NO_OS_SANDBOX.contains("--allow"), "{NO_OS_SANDBOX}");
    }

    /// The command is the found interpreter, with no permission granted.
    #[test]
    fn the_command_runs_the_found_deno_with_no_permissions() {
        for reload in [false, true] {
            let c = command(Path::new("/usr/local/bin/deno"), Path::new("/plugins/x/main.ts"), reload);
            assert_eq!(c.get_program(), "/usr/local/bin/deno");
            let args: Vec<String> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            assert_eq!(&args[..3], ["run", "--no-prompt", "--quiet"], "{args:?}");
            assert!(
                !args.iter().any(|a| a.starts_with("--allow-") || a == "-A"),
                "granted a Deno permission: {args:?}"
            );
            assert_eq!(args.last().map(String::as_str), Some("/plugins/x/main.ts"));
            assert_eq!(args.contains(&"--watch".to_string()), reload, "{args:?}");
            assert_eq!(args.contains(&"--no-clear-screen".to_string()), reload, "{args:?}");
        }
    }
}

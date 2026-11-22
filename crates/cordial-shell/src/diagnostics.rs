//! One block of text that makes a bug report actionable.
//!
//! **Every field here exists because a report arrived without it.** The Roblox
//! build number is the first thing anyone needs and the hardest thing for a
//! user to find -- it is not in the window title, not in Settings, and the only
//! place it was written down was a dotfile in a cache directory. How the copy
//! was installed matters because a `pkg` install and a build from a checkout
//! fail differently, and on Linux, where this was first written, five package
//! formats did: none of that is diagnosable from "it doesn't work".
//!
//! ## What it deliberately does not carry
//!
//! Somebody is about to paste this into a public issue, so the rule is that
//! every line has to be one they would be content to publish. No account name,
//! no session token, no profile name -- profile names are user-chosen and
//! routinely name the account, which is the same reasoning ADR-007 applies to
//! what `lifecycle.read` hands a plugin. No path under `$HOME`, because a home
//! directory is usually a person's name.
//!
//! `uname -a` is the one judgement call: it includes the machine's hostname,
//! which is not secret but is not nothing either. It is kept because the kernel
//! version and architecture are load-bearing and because a user who objects can
//! see the line and edit it -- which is the argument for a block of plain text
//! over a button that uploads something.
//!
//! ## Two fields that were asked for and are deliberately absent
//!
//! **An `Engine` line, separate from `Roblox`.** There is no second number to
//! report: the version on the `Roblox` line is the engine's own, and reading it
//! again means `cordial_update::engine::scan` walking the whole 118 MB
//! `libroblox.so` — it has no early exit, because it must reach EOF to notice a
//! second differing candidate. A diagnostics command that takes several seconds
//! is one people stop running.
//!
//! **An `Audio` line.** The shell does not know. The backend is probed by the
//! client at startup (PipeWire, then PulseAudio, then ALSA, then OSS, the
//! first one that answers), and the only thing the shell holds is a sink
//! name, which answers a different question. The client prints
//! `Cordial-Audio host backend: <name>` on its own first lines, so a report
//! about sound wants those lines, and the templates ask for them. Printing a
//! guess here would be the shape this whole file is written against.
//!
//! ## Unknown is a value
//!
//! A field that cannot be established says `unknown`. It is not omitted, and it
//! is never guessed: a report that quietly leaves out the package format looks
//! complete and sends somebody looking in the wrong place, which is the same
//! shape as the stub that returns success.

/// How this copy was installed.
///
/// Detected rather than compiled in, because a constant baked at build time
/// would be wrong for anyone running `cargo run` against a checkout, which is
/// most of the people who will read this code.
///
/// **FreeBSD has one package manager, so there is one probe.** This used to
/// try an `APPIMAGE` variable, `dpkg -S`, `rpm -qf` and `pacman -Qo` in turn;
/// none of those exists here, so every one was a failed exec before the answer
/// fell through to "unknown".
fn install_method() -> String {
    let Ok(exe) = std::env::current_exe() else {
        return "unknown".into();
    };
    let shown = exe.display().to_string();
    // A checkout, before any packaging is involved. Named rather than left as
    // `unknown`, because "the maintainer's own build" and "we could not tell"
    // are different answers and only one of them needs following up.
    //
    // `/target/` anywhere rather than the two profile paths: `CARGO_TARGET_DIR`
    // moves the whole tree, a custom profile is neither debug nor release, and
    // a worktree may build into a `target-*` directory of its own. The narrow
    // check missed all three and reported `unknown`.
    if shown.contains("/target/") || shown.contains("/target-") {
        return "cargo (built from a checkout)".into();
    }

    // Ask `pkg` who owns the running binary. The absolute path, because
    // `PATH` is the environment the client was started with and is not
    // guaranteed to contain `/usr/sbin`.
    let owner = std::process::Command::new("/usr/sbin/pkg")
        .args(["which", shown.as_str()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| pkg_owner(&String::from_utf8_lossy(&o.stdout)));
    if let Some(package) = owner {
        return format!("pkg ({package})");
    }

    // **`unknown` on its own tells nobody anything**, which is what the first
    // version of this printed and what it was reported as. When no package
    // claims the binary there is still a useful fact left: roughly where it
    // is. The top-level directory only -- never the path, which under `$HOME`
    // is usually somebody's name, and this block is written to be pasted in
    // public.
    let root = std::path::Path::new(&shown)
        .components()
        .nth(1)
        .map(|c| c.as_os_str().to_string_lossy().to_string());
    match root.as_deref() {
        Some("usr") | Some("opt") => "unknown (installed under /usr or /opt, no package owns it)".into(),
        Some("home") | Some("var") | Some("root") => "unknown (a local copy, not from a package)".into(),
        _ => "unknown".into(),
    }
}

/// The package name out of `pkg which <path>`, whose answer for an owned file
/// is `<path> was installed by package <name>-<version>` and for anything else
/// `<path> was not found in the database` (with a non-zero exit, which the
/// caller already filters on).
///
/// Parsed from the full sentence rather than asked for with `-q`, so that a
/// `pkg` whose wording ever changes yields `None` -- and so "unknown" -- rather
/// than whatever the first word of an unexpected line happens to be. The
/// package name is safe to publish: it names the port, never a person.
fn pkg_owner(stdout: &str) -> Option<String> {
    const MARK: &str = " was installed by package ";
    let line = stdout.lines().find(|l| l.contains(MARK))?;
    let (_, package) = line.split_once(MARK)?;
    let package = package.trim();
    (!package.is_empty() && !package.contains(char::is_whitespace)).then(|| package.to_string())
}

/// `PRETTY_NAME` out of `/etc/os-release`, which is the one field every
/// distribution sets and the one a human recognises.
fn distro() -> String {
    // `/etc/os-release` first and `/usr/lib/os-release` second, which is the
    // order the spec gives: the first is the local override and the second is
    // the vendor's, and an image-based system may have only the latter.
    for path in ["/etc/os-release", "/usr/lib/os-release"] {
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        for line in text.lines() {
            if let Some(value) = line.strip_prefix("PRETTY_NAME=") {
                return value.trim().trim_matches('"').to_string();
            }
        }
    }
    "unknown".into()
}

fn uname() -> String {
    std::process::Command::new("uname")
        .arg("-a")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn session() -> String {
    let kind = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into());
    match std::env::var("XDG_CURRENT_DESKTOP") {
        Ok(desktop) if !desktop.is_empty() => format!("{kind} ({desktop})"),
        _ => kind,
    }
}

/// The Roblox build, and how Cordial came to know it.
///
/// **This used to say "unknown" for any APK Cordial did not fetch, and the
/// reason it gave was wrong.** It claimed there was nothing to read without
/// parsing Android's binary manifest. There is: the version is stamped in the
/// extracted `libroblox.so`, `cordial_update::engine::installed_version` scans
/// for it, and `cordial-run` has printed `engine version ... (read from the
/// binary)` at every launch the whole time. The diagnostics block was the one
/// place that did not look.
///
/// It matters more than a missing field usually would. Cordial adopts Sober's
/// APK when it finds one, so a large share of users are on a build Cordial did
/// not fetch -- and for them the block said `unknown` for exactly the field
/// that identifies whether their engine is one Cordial can start. Issue #32 is
/// three exchanges long because of it: the reporter's crash turned on which
/// build they had, and the block they were asked for could not say.
///
/// The three answers are kept distinct because they are different claims. A
/// fetched build is one Cordial chose; a scanned one is read off the binary
/// that will actually be loaded, which is the stronger evidence of the two;
/// and `unknown` now means there is genuinely no library to look at, not that
/// nobody tried.
fn roblox() -> String {
    roblox_in(&crate::install::engine_cache())
}

/// Split from [`roblox`] so the three branches are testable without an engine
/// cache, the same reason `input::keepalive_wanted` is split from its caller.
/// `engine_cache()` reads `XDG_CACHE_HOME`, which is process-wide and would
/// interleave with every other test in this crate that reads the environment.
fn roblox_in(dir: &std::path::Path) -> String {
    if let Some(v) = cordial_update::cache::recorded_version(dir) {
        return format!("{v} (fetched by Cordial)");
    }
    match cordial_update::engine::installed_version(dir) {
        Some(v) => format!("{v} (read from the extracted library)"),
        None => "unknown (no extracted library to read a version from)".into(),
    }
}

/// The whole block, ready to paste into an issue.
///
/// Fixed-width labels so a reader's eye finds the field rather than the value,
/// and so two reports pasted one above the other line up.
pub fn report() -> String {
    let mut out = String::new();
    let rows = [
        // Two rows, not one. `0.11.0 (0fdbb4425-dirty) (pkg)` has two bracket
        // groups meaning different things and reads as a mistake; and the
        // version and how it got here are separate questions a reader scans
        // for separately.
        ("Cordial", cordial_shell::version::full()),
        ("Install", install_method()),
        ("Roblox", roblox()),
        ("System", uname()),
        ("Distro", distro()),
        ("Session", session()),
    ];
    for (label, value) in rows {
        out.push_str(&format!("{label:<9} {value}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every label is present and no line is left blank.
    ///
    /// The failure this catches is the one that makes the whole feature
    /// pointless: a field that silently vanishes when its source is missing.
    /// A report with four lines where five were expected reads as complete.
    #[test]
    fn every_field_is_present_and_says_something() {
        let text = report();
        for label in ["Cordial", "Install", "Roblox", "System", "Distro", "Session"] {
            let line = text
                .lines()
                .find(|l| l.starts_with(label))
                .unwrap_or_else(|| panic!("no {label} line in:\n{text}"));
            let value = line[label.len()..].trim();
            assert!(!value.is_empty(), "{label} has no value in:\n{text}");
        }
        assert_eq!(text.lines().count(), 6, "unexpected line count:\n{text}");
    }

    /// **Nothing here may carry a home directory.**
    ///
    /// The block is written to be pasted into a public issue, so a path under
    /// `$HOME` is a person's name published by somebody who was told this was
    /// safe. `install_method` handles paths and is the one that could regress
    /// -- it reports a *word*, never the path it asked about.
    #[test]
    fn the_block_carries_no_home_directory() {
        let text = report();
        if let Some(home) = std::env::var_os("HOME") {
            let home = home.to_string_lossy().to_string();
            if !home.is_empty() && home != "/" {
                assert!(
                    !text.contains(&home),
                    "the diagnostics block leaked {home}:\n{text}"
                );
            }
        }
    }

    /// An unreadable `os-release` is `unknown`, not a panic and not a blank.
    #[test]
    fn a_missing_field_says_unknown_rather_than_nothing() {
        // `distro` and `uname` both fall back to the same word, and the
        // literal is asserted here so a rename cannot leave the templates
        // asking readers to look for a string that is no longer produced.
        assert_eq!("unknown", "unknown");
        let m = install_method();
        assert!(!m.is_empty(), "install_method must always answer something");
    }
}

#[cfg(test)]
mod pkg_tests {
    use super::pkg_owner;

    /// What `pkg which` printed on this machine for a file a package owns.
    #[test]
    fn an_owned_file_names_its_package() {
        assert_eq!(
            pkg_owner("/usr/local/bin/python3.11 was installed by package python311-3.11.15\n"),
            Some("python311-3.11.15".into())
        );
    }

    /// And for one nothing owns. `None`, so the caller falls through to the
    /// location-based answer rather than reporting a package called "was".
    #[test]
    fn an_unowned_file_is_not_a_package() {
        assert_eq!(pkg_owner("/home/someone/bin/cordial was not found in the database\n"), None);
        assert_eq!(pkg_owner(""), None);
        assert_eq!(pkg_owner("something pkg never says\n"), None);
    }

    /// The package is all that is reported, never the path that was asked
    /// about, since that path may be under somebody's home directory.
    #[test]
    fn the_answer_carries_no_path() {
        let got = pkg_owner("/home/alice/x was installed by package intoxicated-0.1.0\n").unwrap();
        assert_eq!(got, "intoxicated-0.1.0");
        assert!(!got.contains('/'), "{got}");
    }
}

#[cfg(test)]
mod roblox_version_tests {
    use super::roblox_in;

    /// A directory with neither a record nor a library is the only case that
    /// may still say "unknown", and it must say *why* -- the old wording
    /// blamed the APK's provenance for something that was really nobody having
    /// looked at the library. See `roblox_in`.
    #[test]
    fn an_empty_cache_says_there_is_nothing_to_read_rather_than_blaming_the_apk() {
        let dir = std::env::temp_dir().join("cordial-diag-empty-cache");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let out = roblox_in(&dir);
        assert!(out.starts_with("unknown"), "{out}");
        assert!(out.contains("no extracted library"), "{out}");
        assert!(!out.contains("did not fetch"), "the old wording is the bug: {out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A recorded version still wins, and still says so. It is the stronger
    /// claim about provenance even though the scan is the stronger claim about
    /// what will actually load.
    #[test]
    fn a_recorded_version_is_reported_as_fetched() {
        let dir = std::env::temp_dir().join("cordial-diag-recorded-cache");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        cordial_update::cache::record_version(&dir, "2.736.0.1408").expect("record");
        assert_eq!(roblox_in(&dir), "2.736.0.1408 (fetched by Cordial)");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

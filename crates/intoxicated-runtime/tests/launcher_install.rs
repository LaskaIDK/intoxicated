//! Run the packaged launcher layout from an unrelated working directory.
//! Fake private binaries keep these checks independent of Roblox and X11.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Install {
    root: PathBuf,
    launcher: PathBuf,
}

impl Install {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("launcher_install")
            .join(name);
        let _ = fs::remove_dir_all(&root);
        let prefix = root.join("prefix with spaces");
        fs::create_dir_all(prefix.join("bin")).unwrap();
        fs::create_dir_all(root.join("home")).unwrap();
        fs::create_dir_all(root.join("elsewhere")).unwrap();
        let launcher = prefix.join("bin/intoxicated");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/freebsd/intoxicated"),
            &launcher,
        )
        .unwrap();
        Self { root, launcher }
    }

    fn ready(&self) {
        let binaries = self
            .launcher
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("libexec/intoxicated");
        fs::create_dir_all(&binaries).unwrap();
        for name in ["intoxicated-run", "intoxicated-fetch"] {
            let path = binaries.join(name);
            fs::write(
                &path,
                "#!/bin/sh\nprintf '%s\\n' \"$0\" \"$INTOXICATED_KEEP_FLAGS\"\n",
            )
            .unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let apk = self.root.join("cache/intoxicated/apk");
        fs::create_dir_all(apk.join("lib/x86_64")).unwrap();
        fs::write(apk.join("candidate-0.apk"), "").unwrap();
        fs::write(apk.join("lib/x86_64/libroblox.so"), "").unwrap();
    }

    fn command(&self) -> Command {
        let mut c = Command::new("/bin/sh");
        c.arg(&self.launcher)
            .current_dir(self.root.join("elsewhere"))
            .env_clear()
            .env("HOME", self.root.join("home"))
            .env(
                "PATH",
                "/sbin:/bin:/usr/sbin:/usr/bin:/usr/local/sbin:/usr/local/bin",
            )
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("INTOXICATED_FPS", "off")
            .env("INTOXICATED_VIDEO_MEMORY", "off");
        c
    }

    fn succeeded(output: Output) -> String {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
}

impl Drop for Install {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn packaged_launch_needs_no_checkout_and_preserves_flag_overrides() {
    let install = Install::new("launch");
    install.ready();
    let out = Install::succeeded(install.command().output().unwrap());
    assert!(out.contains("/prefix with spaces/libexec/intoxicated/intoxicated-run\n"));
    assert!(out.ends_with("off\n"));
    for value in ["on", "off", "0"] {
        let out = Install::succeeded(
            install
                .command()
                .env("INTOXICATED_KEEP_FLAGS", value)
                .output()
                .unwrap(),
        );
        assert!(out.ends_with(&format!("{value}\n")));
    }
}

#[test]
fn help_needs_no_runtime_download_or_profile() {
    let install = Install::new("help");
    let out = Install::succeeded(install.command().arg("--help").output().unwrap());
    assert!(out.starts_with("Usage: intoxicated"));
    assert!(!install.root.join("cache").exists());
    assert!(!install.root.join("data").exists());
}

#[test]
fn broken_install_fails_before_download_or_profile_changes() {
    let install = Install::new("broken");
    let out = install.command().output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("reinstall the intoxicated package"));
    assert!(!install.root.join("cache").exists());
    assert!(!install.root.join("data").exists());
}

#[test]
fn installed_update_uses_packaged_fetcher_without_cargo() {
    let install = Install::new("update");
    install.ready();
    // The fake fetcher cannot produce an APK. Its path in stderr proves it
    // was invoked; the launcher must report failure without replacing cache.
    let out = install.command().arg("--update-apk").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("/prefix with spaces/libexec/intoxicated/intoxicated-fetch"));
    assert!(stderr.contains("the mirror returned no candidate-0.apk"));
    assert!(!stderr.contains("building the APK fetcher"));
    assert!(install
        .root
        .join("cache/intoxicated/apk/candidate-0.apk")
        .exists());
}

#[test]
fn first_launch_creates_cache_and_flags_using_the_installed_fetcher() {
    let install = Install::new("first-launch");
    install.ready();
    fs::remove_dir_all(install.root.join("cache")).unwrap();
    let fetcher = install
        .launcher
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("libexec/intoxicated/intoxicated-fetch");
    fs::write(
        &fetcher,
        r#"#!/bin/sh
mkdir -p "$1/lib/x86_64"
printf apk > "$1/candidate-0.apk"
printf engine > "$1/lib/x86_64/libroblox.so"
"#,
    )
    .unwrap();
    let out = Install::succeeded(
        install
            .command()
            .env_remove("INTOXICATED_FPS")
            .env_remove("INTOXICATED_VIDEO_MEMORY")
            .output()
            .unwrap(),
    );
    assert!(out.contains("/libexec/intoxicated/intoxicated-run\n"));
    assert_eq!(
        fs::read(install.root.join("cache/intoxicated/apk/candidate-0.apk")).unwrap(),
        b"apk"
    );
    assert!(!install.root.join("cache/intoxicated/apk.lock").exists());
    let flags: serde_json::Value = serde_json::from_slice(
        &fs::read(
            install
                .root
                .join("data/intoxicated/profiles/default/flags.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(flags["DFIntTaskSchedulerTargetFps"], "9999");
    assert_eq!(flags["FIntRenderForceVideoMemorySize"], "1610612736");
}

#[test]
fn checkout_launcher_resolves_its_own_location() {
    let mut install = Install::new("source");
    install.ready();
    let source = install.root.join("checkout");
    fs::create_dir_all(source.join("packaging/freebsd")).unwrap();
    fs::create_dir_all(source.join("target")).unwrap();
    fs::write(source.join("Cargo.toml"), "").unwrap();
    let launcher = source.join("packaging/freebsd/intoxicated");
    fs::copy(&install.launcher, &launcher).unwrap();
    fs::rename(
        install
            .launcher
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("libexec/intoxicated"),
        source.join("target/release"),
    )
    .unwrap();
    install.launcher = launcher;
    let out = Install::succeeded(install.command().output().unwrap());
    assert!(out.contains("/checkout/target/release/intoxicated-run\n"));
}

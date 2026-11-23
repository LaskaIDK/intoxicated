//! A launch reads its flag overrides from the profile it was given, and the
//! overrides file from before profiles existed moves into that profile.
//!
//! An integration test, so it has a process of its own:
//! `flag_layers::collect` migrates the legacy overrides file behind a
//! `std::sync::Once`, and the profile is fixed through `profile::set_active`,
//! a `OnceLock`. Both are per-process facts, so this needs a process that has
//! not already decided them, which is what an integration test is.

#[test]
fn a_launch_reads_its_flags_from_the_profile_it_was_given() {
    let root = std::env::temp_dir().join(format!("intoxicated-profile-config-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let config = root.join("config");
    let profile = root.join("profiles/alt");
    std::fs::create_dir_all(config.join("cordial")).unwrap();
    std::fs::create_dir_all(&profile).unwrap();
    std::env::set_var("XDG_CONFIG_HOME", &config);
    // A file named outright would skip the migration and the profile both.
    std::env::remove_var("INTOXICATED_FLAGS");

    // The profile arrives as one decision, the way `--profile` hands it over,
    // and everything below is resolved from it.
    intoxicated_runtime::profile::set_active(profile.clone()).expect("the first profile is accepted");

    let legacy = config.join("cordial/flags.json");
    let document = r#"{"FIntTaskSchedulerAutoThreadLimit":"8"}"#;
    std::fs::write(&legacy, document).unwrap();

    // Collecting moves the legacy file into the profile on the way, once,
    // and the moved values are actually in the layer that comes back -- not
    // only on disk for the next launch.
    let layers = intoxicated_runtime::flag_layers::collect();
    assert!(!legacy.exists(), "the legacy file must be moved, not copied");
    let resolved = intoxicated_runtime::flag_layers::resolve(layers);
    assert_eq!(
        resolved.get("FIntTaskSchedulerAutoThreadLimit").map(|r| r.value.as_str()),
        Some("8"),
        "{resolved:?}"
    );
    let moved = std::fs::read_to_string(profile.join("flags.json")).expect("the profile has the flags now");
    assert_eq!(moved.trim(), document);

    let _ = std::fs::remove_dir_all(&root);
}

//! What ADR-013 claims about a *running* client, checked by running one half of
//! it rather than by reading the code.
//!
//! `flag_layers::collect` migrates the legacy overrides file behind a
//! `std::sync::Once`, and the profile is fixed through `profile::set_active`,
//! a `OnceLock`. Both are per-process facts, so this needs a process that has
//! not already decided them, which is what an integration test is.

#[test]
fn a_launch_reads_its_flags_from_the_profile_it_was_given() {
    let root = std::env::temp_dir().join(format!("cordial-profile-config-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let config = root.join("config");
    let profile = root.join("profiles/alt");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::create_dir_all(config.join("cordial")).unwrap();

    std::env::set_var("XDG_CONFIG_HOME", &config);
    std::env::remove_var("INTOXICATED_FLAGS");

    // The profile arrives as one decision, the way `--profile` hands it over,
    // and everything below is resolved from it.
    cordial_runtime::profile::set_active(profile.clone()).unwrap();

    // A user with overrides from before ADR-013, in the old global place.
    let legacy_flags = config.join("cordial/flags.json");
    std::fs::write(&legacy_flags, r#"{"FIntTaskSchedulerAutoThreadLimit":"8"}"#).unwrap();

    // The legacy overrides file moves on the first read of the user's flags,
    // and the moved values are actually in the layer that comes back -- not
    // merely present on disk somewhere.
    let layers = cordial_runtime::flag_layers::collect();
    assert!(!legacy_flags.exists(), "the legacy overrides file should have moved");
    let resolved = cordial_runtime::flag_layers::resolve(layers);
    assert_eq!(
        resolved["FIntTaskSchedulerAutoThreadLimit"].value, "8",
        "the moved overrides must still be in effect"
    );
    assert_eq!(
        std::fs::read_to_string(profile.join("flags.json")).unwrap().trim(),
        r#"{"FIntTaskSchedulerAutoThreadLimit":"8"}"#
    );

    let _ = std::fs::remove_dir_all(&root);
}

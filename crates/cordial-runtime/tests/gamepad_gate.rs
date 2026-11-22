//! The gate that stops gamepad support being a stub that lies.
//!
//! The gate is the only thing standing between a partial symbol resolution and
//! a client that reports a connected pad, accepts button events, and never
//! tells the engine which buttons exist -- which looks like working gamepad
//! support while half the inputs silently do nothing. AGENTS.md calls that the
//! worst shape a stub can take, because the failure surfaces nowhere near its
//! cause.
//!
//! **One test for the gate, and it is one on purpose.** The six pointers live in
//! process-wide `AtomicPtr` statics, so every test in this binary shares them,
//! and `set_gamepad_natives` deliberately does not clear a previous store when
//! it refuses a partial set. The partial case therefore has to run before the
//! complete one or it is testing nothing. A second `#[test]` here would order
//! itself however the harness felt like, which is the same reasoning
//! `profile_configuration.rs` records for its own single test.

/// Fake pointers. Never dereferenced: the gate only ever asks whether a
/// pointer is null, and a real one would need an engine to resolve it against.
fn fake(n: usize) -> *mut std::ffi::c_void {
    n as *mut std::ffi::c_void
}

/// A partial symbol set must be refused whole, and must not half-arm the path.
///
/// The failure this exists to catch: `libroblox.so` renames or drops one of the
/// six between builds, five resolve, and Cordial wires up axis and button
/// delivery without ever calling
/// `nativeSetGamepadSupportedKeyWithGamepadType`. The engine is then told a pad
/// arrived and never told what it can do, so some inputs work and some vanish.
/// A user reports "my controller half works" and nothing in the log says why.
///
/// The order below is load-bearing, not stylistic -- see the module comment.
#[test]
fn a_missing_native_refuses_the_whole_set_and_arms_nothing() {
    use cordial_runtime::android::input::{gamepad_natives_ready, set_gamepad_natives};

    assert!(
        !gamepad_natives_ready(),
        "the statics must start null, or the partial case below is measuring a previous store"
    );

    // Five resolve, the capability-declaration native does not.
    let missing = set_gamepad_natives(fake(1), fake(2), fake(3), fake(4), std::ptr::null_mut(), fake(6));
    assert_eq!(
        missing,
        vec!["nativeSetGamepadSupportedKeyWithGamepadType"],
        "the refusal must name what was missing; a bare bool would leave a build \
         with a renamed symbol undiagnosable from a log"
    );
    assert!(
        !gamepad_natives_ready(),
        "a refused set must store nothing -- storing five of six is the half-armed \
         state this gate exists to make unreachable"
    );

    // Two missing, to show the report is not a special case for one name.
    let missing = set_gamepad_natives(
        std::ptr::null_mut(),
        fake(2),
        fake(3),
        fake(4),
        fake(5),
        std::ptr::null_mut(),
    );
    assert_eq!(
        missing,
        vec![
            "nativeGamepadConnectEventWithGamepadType",
            "nativeSetGamepadSupportedMotionWithGamepadType"
        ]
    );
    assert!(!gamepad_natives_ready());

    // All six, which is the only state that may arm it.
    let missing = set_gamepad_natives(fake(1), fake(2), fake(3), fake(4), fake(5), fake(6));
    assert!(missing.is_empty(), "a complete set must report nothing missing");
    assert!(gamepad_natives_ready(), "a complete set must arm the path");
}

//! Cordial's implementation of the Android NDK APIs in `libandroid.so`.
//!
//! Thirty-two functions across four groups, all currently stubbed except assets:
//!
//! | Group | Functions | State |
//! |---|---|---|
//! | `AAsset*` | 6, and 2 more for `dlsym` | implemented, read from the APK; see [`assets`] |
//! | `ANativeWindow_*` | 9 | implemented over the X11 window; see [`native_window`] and [`x11_window`] |
//! | `ALooper_*` | 7, and `ALooper_wake` | implemented over kqueue; see [`looper`] |
//! | `AConfiguration_*` | 9 | implemented — see [`config`] |
//!
//! The order is not arbitrary: assets gate everything, because the engine cannot
//! load a shader or a font without them. See docs/design/path-to-a-frame.md.

pub mod assets;
pub mod clipboard;
pub mod config;
pub mod etc2;
pub mod frame_capture;
pub mod gl_probe;
pub use gl_probe as gl;
pub mod glcount;
pub mod image_reader;
pub mod input;
pub mod looper;
pub mod native_window;
pub mod physical_size;
pub mod present_stats;
pub mod system;
pub mod vk_layer;
pub mod vulkan_etc;
pub mod x11_clipboard;
pub mod x11_window;

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};

static TRACE: AtomicBool = AtomicBool::new(false);

/// Log every Android API call. AGDK's `initializeNativeCode` returns a bare 0 on
/// failure with nothing logged, so the only way to find where it stopped is to
/// watch which of these it reached.
pub fn set_trace(on: bool) {
    TRACE.store(on, Ordering::Relaxed);
}

pub(crate) fn trace(args: std::fmt::Arguments<'_>) {
    if TRACE.load(Ordering::Relaxed) {
        eprintln!("[android] {args}");
    }
}

/// Say that a switch was renamed, when only its old name is set. Called
/// where the new name is read, once.
pub(crate) fn warn_if_renamed(old: &str, new: &str) {
    if std::env::var_os(old).is_some() && std::env::var_os(new).is_none() {
        eprintln!("[android] {old} is now {new}; the old name is ignored");
    }
}

// ------------------------------------------------------------ display window
//
// X11 (`x11_window.rs`) is the only display backend. These are the entry points
// the rest of the crate uses for the one window.

/// Open the host window.
pub fn open_window(width: u32, height: u32, title: &str) -> Result<&'static x11_window::HostWindow, String> {
    x11_window::open(width, height, title)
}

/// The canvas in pixels, and `(0, 0)` before there is a window.
///
/// `nativePassInput` takes the surface size as two of its six arguments, and a
/// scripted touch has no host event to read it off. Zero is what "there is no
/// window" honestly looks like: it is also a handle of 0, so nothing reaches
/// the engine on that path anyway and there is no wrong size to be believed.
pub fn canvas_size() -> (i32, i32) {
    x11_window::current().map(|w| w.geometry()).map(|(w, h, _)| (w, h)).unwrap_or((0, 0))
}

/// The window's input connection descriptor, for the looper to watch
/// alongside the engine's own fds. `None` before a window has been opened.
pub fn connection_fd() -> Option<c_int> {
    x11_window::current().map(|w| w.connection_fd())
}

/// TEMPORARY INSTRUMENTATION -- not for commit.
/// Fullscreen on or off, from a scripted run. See
/// `x11_window::HostWindow::set_fullscreen`.
pub fn backend_set_fullscreen(on: bool) {
    if let Some(w) = x11_window::current() {
        w.set_fullscreen(on);
    }
}

/// Whether the user has closed the engine's window.
///
/// `x11_window.rs` advertises `WM_DELETE_WINDOW` and records the window manager's
/// close request in its own `WINDOW_CLOSED` flag (see its `CLIENT_MESSAGE`
/// handler); that is what makes the close button end the process.
///
/// **This used to answer `false` unconditionally on X11.** That holds only
/// while a `--run` timer is set. The `intoxicated` launcher runs `--run 0` (no
/// timer, run until the window closes), so the close button did nothing and
/// the process stayed alive with no window -- the reported bug.
/// `INTOXICATED_NO_CLOSE_EXIT` still gates whether it ends the run.
pub fn window_closed() -> bool {
    x11_window::window_closed()
}

/// Drain and deliver whatever host input is queued.
pub fn pump_input_events(handle: i64) {
    x11_window::pump_input_events(handle)
}

/// Whether host input is already queued in this process, where the looper's
/// wait on the display connection cannot see it.
pub fn input_backlog() -> bool {
    x11_window::input_backlog()
}

/// Everything the Android layer implements so far.
pub fn overrides() -> Vec<(&'static str, *mut c_void)> {
    let mut v = assets::overrides();
    v.extend(config::overrides());
    v.extend(looper::overrides());
    v.extend(image_reader::overrides());
    v.extend(native_window::overrides());
    v
}

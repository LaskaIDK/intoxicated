//! A development control surface: a socket that drives Cordial's own input and
//! captures its own framebuffer, so an agent can test the client without a
//! human at the keyboard.
//!
//! This exists because of what debugging Cordial actually costs. On 2026-08-21
//! a rendering bug took most of a session and every wrong turn in it was an
//! instrument failure rather than a reasoning failure: `mainWorkCallback` was
//! read as a per-frame heartbeat when it fires exactly twice in healthy runs
//! too, `onFlagsLoaded`'s byte count looked like a delivery readout and is a
//! constant, and present counts collapse to 1.0/s from the idle throttle
//! whenever input is not being driven. Meanwhile nothing here could screenshot
//! a Wayland surface at all -- five methods were tried and all five were
//! refused by the compositor or the kernel -- so every visual check ended with
//! a human being asked to look at the window and describe it.
//!
//! **Two rules shape the whole design, and both come from AGENTS.md.**
//!
//! Input is delivered by calling Cordial's own `input::pass_*` entry points,
//! never by synthesising events at the compositor. `XTestFake*`, `ydotool`,
//! `wlr-virtual-keyboard` and the RemoteDesktop portal all land on whatever
//! has focus, which is the developer's session, and one of them has already
//! hijacked a cursor mid-session. Cordial *is* the client, so there is nothing
//! to send through: the calls go straight in.
//!
//! And nothing here reads Roblox's internal state. The engine publishes no
//! accessibility tree -- measured on 2026-08-21, four ways, all negative; see
//! ADR-019 -- so there is no semantic element list to offer
//! and obtaining one would mean engine introspection, which ADR-001 and
//! ADR-003 place permanently out of scope. This surface works in coordinates
//! and pixels, which is exactly what a human tester has.
//!
//! Off unless asked for. The socket is created only when `CORDIAL_DEV_CONTROL`
//! is set, it lives inside the profile directory so ADR-012's one-instance
//! rule covers it, and no plugin can reach it: ADR-007 gives plugins effects
//! rather than channels, and a socket that drives input is precisely the
//! channel ADR-003 exists to prevent.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// One queued instruction, drained by the pump.
///
/// Queued rather than executed on the socket thread because the engine's input
/// natives are called from the pump everywhere else in this codebase --
/// `CORDIAL_SCRIPT` included -- and an engine that has only ever been handed
/// input from one thread is not somewhere to discover thread-safety from.
#[derive(Debug, Clone)]
pub enum Cmd {
    Move { x: f32, y: f32 },
    Button { x: f32, y: f32, down: bool, button: i32 },
    Key { down: bool, evdev: i32, modifiers: i32 },
    Text(String),
    Scroll { x: f32, y: f32, detents: f32 },
    /// Fullscreen the window, or restore it.
    ///
    /// Here because a resize is the one condition that has ever produced the
    /// render stall this surface was built to investigate, and until now the
    /// only way to drive one was `CORDIAL_SCRIPT`, which is fixed at launch --
    /// so provoking it meant restarting the client, which loses the state you
    /// were trying to provoke it in.
    Fullscreen(bool),
    /// A real focus change, handled exactly as a `FocusIn`/`FocusOut` from
    /// the X server would be (keys and buttons released on a loss, the
    /// engine told). Nothing is sent to the X server.
    Focus(bool),
    /// An X key event built in this process and run through the window's own
    /// key dispatch: X keycode (evdev + 8) and X modifier state. Nothing is
    /// sent to the X server; see `x11_window::HostWindow::devctl_xkey`.
    XKey { down: bool, keycode: u32, state: u32 },
}

/// Queued commands, each with when its line was read, for the latency trace.
static QUEUE: Mutex<Vec<(std::time::Instant, Cmd)>> = Mutex::new(Vec::new());

/// Commands accepted since start, so `info` can show the surface is live even
/// when the thing being driven is not.
static ACCEPTED: AtomicU64 = AtomicU64::new(0);

fn push(c: Cmd) {
    if let Ok(mut q) = QUEUE.lock() {
        q.push((std::time::Instant::now(), c));
    }
    ACCEPTED.fetch_add(1, Ordering::Relaxed);
    // Applied on the pump's next iteration; without the wake that is after
    // its wait, up to 50 ms on an idle client.
    crate::android::looper::wake_pump();
}

/// Take everything queued. Called once per pump tick.
pub fn drain() -> Vec<(std::time::Instant, Cmd)> {
    match QUEUE.lock() {
        Ok(mut q) if !q.is_empty() => std::mem::take(&mut *q),
        _ => Vec::new(),
    }
}

/// Where the socket lives for this profile.
///
/// Inside the profile directory rather than `XDG_RUNTIME_DIR` so that the
/// profile lock already decides who owns it: two instances cannot share a
/// profile, so they cannot collide on this either.
pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("CORDIAL_DEV_CONTROL_SOCKET") {
        return PathBuf::from(p);
    }
    crate::profile::active().join("devctl.sock")
}

/// Whether the surface was asked for.
pub fn enabled() -> bool {
    matches!(std::env::var("CORDIAL_DEV_CONTROL").as_deref(), Ok(v) if v != "0" && !v.is_empty())
}

/// Start the listener, if it was asked for.
///
/// Failure to bind is reported and then ignored: a development aid that
/// refuses to launch the client would be worse than one that is absent, and
/// the caller has no better answer than carrying on without it.
pub fn start() {
    if !enabled() {
        return;
    }
    let path = socket_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // A stale socket from a killed instance would otherwise make every later
    // run fail to bind. Safe because the profile lock has already established
    // that no other instance owns this directory.
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            println!("  devctl: could not bind {} ({e}); continuing without it", path.display());
            return;
        }
    };
    println!("  devctl: listening on {}", path.display());
    std::thread::Builder::new()
        .name("cordial-devctl".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                // One connection at a time, handled inline. The clients are
                // test harnesses issuing a command and reading one reply;
                // concurrency here would buy nothing and would make the
                // ordering of queued input ambiguous, which is the one
                // property a test harness actually needs.
                serve(stream);
            }
        })
        .ok();
}

fn serve(stream: UnixStream) {
    let reader = match stream.try_clone() {
        Ok(s) => BufReader::new(s),
        Err(_) => return,
    };
    let mut out = stream;
    for line in reader.lines().map_while(Result::ok) {
        let reply = handle(line.trim());
        if writeln!(out, "{reply}").is_err() {
            return;
        }
        let _ = out.flush();
    }
}

/// The whole protocol: one line in, one line out, `ok` or `err <why>`.
///
/// Line-oriented and textual rather than a framed binary format because every
/// client of this is either a test script or an agent, and both benefit far
/// more from being drivable by `socat` in a pinch than from an efficient
/// encoding. Screenshots are the exception and are written to a path rather
/// than returned inline, so the reply stays one short line.
fn handle(line: &str) -> String {
    let mut it = line.split_whitespace();
    let Some(verb) = it.next() else { return "ok".into() };
    let num = |s: Option<&str>| s.and_then(|v| v.parse::<f32>().ok());
    match verb {
        "ping" => "ok".into(),
        "info" => info_line(),
        "textbox" => textbox_line(),
        // Every input to the pointer-lock decision, including the engine's own
        // answer. See `x11_window::pointer_lock_report`.
        "pointerlock" => crate::android::x11_window::pointer_lock_report(),
        // A test seam for the one input to the lock decision that cannot be
        // produced from outside a game. See `input::FAKE_ENGINE_LOCK` for what
        // a reading taken with it set does and does not establish.
        "fakeenginelock" => match it.next() {
            Some(v @ ("true" | "false" | "clear")) => {
                let code = match v {
                    "true" => 2,
                    "false" => 1,
                    _ => 0,
                };
                crate::android::input::FAKE_ENGINE_LOCK
                    .store(code, std::sync::atomic::Ordering::Relaxed);
                format!("ok fakeenginelock={v}")
            }
            _ => "err fakeenginelock <true|false|clear>".into(),
        },
        // `natives <class>` -- what the engine registered on a Java class, as
        // opposed to what it exported. See `registered_natives`' own doc for
        // the weeks-old wrong conclusion this exists to settle.
        "natives" => match it.next() {
            Some(class) => {
                let list = intoxicated_linker_sys::game_activity::registered_natives(class);
                if list.is_empty() {
                    format!("ok class={class} natives=0")
                } else {
                    format!(
                        "ok class={class} natives={} {list}",
                        list.split_whitespace().count()
                    )
                }
            }
            None => "err natives <java/class/Name>".into(),
        },
        "loopers" => loopers_line(),
        // `buslast <id>`, `bussub <id>` and `deeplink <url>`: the engine's
        // message bus, read and written from the looper the way
        // `deeplink::tick` does it. What a join link publishes and what the
        // Play button publishes could not be compared without them; see
        // `deeplink::dev_request`.
        "buslast" | "bussub" | "deeplink" => {
            let rest: Vec<&str> = it.collect();
            crate::deeplink::dev_request(verb, &rest.join(" "))
        }
        "move" =>match (num(it.next()), num(it.next())) {
            (Some(x), Some(y)) => {
                push(Cmd::Move { x, y });
                "ok".into()
            }
            _ => "err move <x> <y>".into(),
        },
        // A click is a press and a release with a move in front of it, because
        // the engine tracks the pointer position separately from the button
        // and a button arriving at a stale position lands somewhere else.
        "click" => match (num(it.next()), num(it.next())) {
            (Some(x), Some(y)) => {
                let button = it.next().and_then(|b| b.parse::<i32>().ok()).unwrap_or(1);
                push(Cmd::Move { x, y });
                push(Cmd::Button { x, y, down: true, button });
                push(Cmd::Button { x, y, down: false, button });
                "ok".into()
            }
            _ => "err click <x> <y> [button]".into(),
        },
        "down" | "up" => match (num(it.next()), num(it.next())) {
            (Some(x), Some(y)) => {
                let button = it.next().and_then(|b| b.parse::<i32>().ok()).unwrap_or(1);
                push(Cmd::Button { x, y, down: verb == "down", button });
                "ok".into()
            }
            _ => format!("err {verb} <x> <y> [button]"),
        },
        // Keys are evdev codes, matching `input::pass_key_event` and every
        // other caller in the tree. Naming them would mean a second keymap to
        // keep correct, and the one that already exists is the compositor's.
        "key" => {
            let down = matches!(it.next(), Some("down"));
            match it.next().and_then(|v| v.parse::<i32>().ok()) {
                Some(evdev) => {
                    let modifiers = it.next().and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
                    push(Cmd::Key { down, evdev, modifiers });
                    "ok".into()
                }
                None => "err key <down|up> <evdev-code> [modifiers]".into(),
            }
        }
        "tap" => match it.next().and_then(|v| v.parse::<i32>().ok()) {
            Some(evdev) => {
                let modifiers = it.next().and_then(|v| v.parse::<i32>().ok()).unwrap_or(0);
                push(Cmd::Key { down: true, evdev, modifiers });
                push(Cmd::Key { down: false, evdev, modifiers });
                "ok".into()
            }
            None => "err tap <evdev-code> [modifiers]".into(),
        },
        "text" => {
            let rest = line.splitn(2, char::is_whitespace).nth(1).unwrap_or("").trim();
            if rest.is_empty() {
                return "err text <string>".into();
            }
            push(Cmd::Text(rest.to_string()));
            "ok".into()
        }
        "fullscreen" | "windowed" => {
            push(Cmd::Fullscreen(verb == "fullscreen"));
            "ok".into()
        }
        "focus" => match it.next() {
            Some(v @ ("in" | "out")) => {
                push(Cmd::Focus(v == "in"));
                "ok".into()
            }
            _ => "err focus <in|out>".into(),
        },
        // `xkey down|up <x-keycode> [x-state]`: the X key path, driven from
        // inside the process. X keycodes are evdev + 8 (W is 25, Shift_L 50);
        // the state is X's modifier mask (1 Shift, 4 Control, 8 Alt).
        "xkey" => {
            let down = match it.next() {
                Some("down") => true,
                Some("up") => false,
                _ => return "err xkey <down|up> <x-keycode> [x-state]".into(),
            };
            match it.next().and_then(|v| v.parse::<u32>().ok()) {
                Some(keycode) if (8..=255).contains(&keycode) => {
                    let state = it.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                    push(Cmd::XKey { down, keycode, state });
                    "ok".into()
                }
                _ => "err xkey <down|up> <x-keycode 8..255> [x-state]".into(),
            }
        }
        // The input latency trace (`INTOXICATED_TRACE_INPUT_LATENCY=1`).
        "latency" => match it.next() {
            Some("reset") => {
                crate::android::input::latency_reset();
                "ok".into()
            }
            _ => format!("ok {}", crate::android::input::latency_summary()),
        },
        "scroll" => match (num(it.next()), num(it.next()), num(it.next())) {
            (Some(x), Some(y), Some(d)) => {
                push(Cmd::Scroll { x, y, detents: d });
                "ok".into()
            }
            _ => "err scroll <x> <y> <detents>".into(),
        },
        // The capture the compositor would not give us. See `android::frame_capture`.
        "screenshot" => match it.next() {
            Some(path) => match crate::android::vk_layer::request_capture(path) {
                Ok(desc) => format!("ok {desc}"),
                Err(e) => format!("err {e}"),
            },
            None => "err screenshot <path>".into(),
        },
        _ => format!("err unknown verb {verb:?}"),
    }
}

/// Counters worth having in one place, so a harness can tell a frozen client
/// from a slow one without a debugger.
///
/// `presents` is the number that actually distinguishes them: a wedged engine
/// leaves it fixed while `polls` keeps climbing, which is exactly the shape the
/// 2026-08-21 freeze turned out to have -- 42 presents and 74 million polls.
fn info_line() -> String {
    let presents =
        crate::android::glcount::QUEUE_PRESENT.load(Ordering::Relaxed);
    let (w, h) = crate::android::vk_layer::last_extent();
    // Fields are only ever appended here: harnesses parse this line.
    // `worst30s` is the longest frame since the last health line (which the
    // summary's 1024-frame window can miss), and `present_mode` the last
    // swapchain's.
    format!(
        "ok presents={presents}{} accepted={} extent={w}x{h} pid={} worst30s={:.1}ms present_mode={}",
        crate::android::present_stats::summary().map(|s| format!(" {s}")).unwrap_or_default(),
        ACCEPTED.load(Ordering::Relaxed),
        std::process::id(),
        crate::android::present_stats::worst_since_health(),
        crate::android::vk_layer::last_present_mode(),
    )
}

/// What the focused field currently contains, so a test can assert on it.
///
/// This is the one reading the text harness could not take. Nothing else here
/// reports it: the editor's own change signal prints nothing, `text ->` prints
/// a byte count rather than the string, and `cordial_screenshot` reads the
/// engine's swapchain, which cannot see a GTK widget at all. So every check of
/// typing before this verb existed asserted on the *path* -- that a spec
/// arrived, that the client survived -- and left "did the right characters end
/// up in the box" to a human squinting at a screenshot. A guard that inserted
/// every character twice would have passed all of it.
///
/// **The text itself is withheld by default**, on the same switch the trace
/// lines use, because a focused field is as often a password box as a search
/// bar and this socket is a development aid rather than a place to leak one.
/// The counts and the caret are always given, and they are enough to catch the
/// failure that switch exists to make visible: doubled characters change
/// `chars`, and the harness can assert on that without ever seeing a field.
///
/// The value is the field `input` keeps for the focused box, read without
/// refilling it: exactly the text and caret the engine was last told.
fn textbox_line() -> String {
    let focus = intoxicated_linker_sys::game_activity::focused_textbox();
    let (text, caret) = crate::android::input::text_buffer_peek();
    format!(
        "ok focus={} gen={} rev={} chars={} bytes={} caret={caret}{} text={}",
        focus.map(|h| h.to_string()).unwrap_or_else(|| "none".into()),
        intoxicated_linker_sys::game_activity::textbox_generation(),
        crate::android::input::text_buffer_revision(),
        text.chars().count(),
        text.len(),
        textbox_font_fields(),
        crate::android::input::redacted(&text),
    )
}

/// The focused box's font-and-alignment ints.
///
/// **`xAlign`/`yAlign` are confirmed (mocktail's `NativeTextBoxInfo`
/// constructor field order, 2026-08-30), and so is `i9` as `font`.**
/// `i10`/`i11` (`textInputType`, `returnKeyType`) are settled by the same
/// evidence but kept numbered here because nothing downstream reads them yet.
/// Before the alignment fields existed this line was the whole experiment for
/// finding the font slot: `cordial_textbox` twice, once on a restyled box and
/// once on a default one as the control, watching which int moved. That is
/// still how a slot this file gets wrong in a future Roblox build would be
/// caught.
///
/// Nothing here is sensitive, so unlike the text there is no switch on it: an
/// alignment, an input type and a font id say nothing about what was typed.
fn textbox_font_fields() -> String {
    let Some(info) = intoxicated_linker_sys::game_activity::focused_textbox_info() else {
        return String::new();
    };
    format!(
        " xAlign={} yAlign={} multiline={} font={} textInputType={} returnKeyType={} \
         textWrapped={}",
        info.x_alignment, info.y_alignment, info.multiline, info.font,
        info.text_input_type, info.return_key_type, info.text_wrapped
    )
}

/// Every ALooper in the process, and whether anything is still happening on it.
///
/// **The reading this exists for is a frozen client.** The startup freeze
/// leaves the engine's own thread inside `ALooper_pollOnce` with the process
/// near idle, and a backtrace cannot tell "waiting between events" from
/// "waiting for an event that can never come" -- both are `epoll_wait`. Three
/// numbers separate them: how many descriptors the looper has registered (zero
/// means only `ALooper_wake` can ever make it return), how long since a poll
/// last found anything, and how long since anybody woke it.
///
/// One line per looper, `tid=` first, because loopers are per-thread and the
/// thread id is what a backtrace gives you to join on.
fn loopers_line() -> String {
    let (now, stats) = crate::android::looper::snapshot();
    let mut out = format!("ok now={now} loopers={}", stats.len());
    for s in &stats {
        out.push_str(&format!(
            " | tid={} fds={} [{}] polls={} events={} wakes={} since_event={}ms since_wake={}ms",
            s.tid,
            s.fds,
            // The descriptors themselves, as `fd:ident:cb`. A count told us a
            // spinning looper had exactly one registration; naming it is what
            // turns that into something to go and look at.
            s.list,
            s.polls,
            s.events,
            s.wakes,
            now.saturating_sub(s.last_event_ms),
            now.saturating_sub(s.last_wake_ms),
        ));
    }
    out
}

/// Monotonic milliseconds since the surface first ran, for the input paths
/// that want an event time. Started lazily rather than at load so that a run
/// which never enables this pays nothing for it.
fn now_ms() -> i64 {
    static CLOCK: OnceLock<std::time::Instant> = OnceLock::new();
    CLOCK.get_or_init(std::time::Instant::now).elapsed().as_millis() as i64
}

/// Apply everything queued. Called from the pump, once per tick.
///
/// The handle is the pump's own `game_activity_handle`; the wheel path is the
/// only one that needs it, because it goes through AGDK's motion queue rather
/// than through a bare native the way the others do.
pub fn apply_queued(handle: i64) {
    for (queued_at, cmd) in drain() {
        crate::android::input::note_devctl_command(queued_at);
        match cmd {
            Cmd::Move { x, y } => crate::android::input::script_move(handle, x, y, now_ms()),
            Cmd::Button { x, y, down, button } => {
                crate::android::input::script_button(handle, x, y, down, button, now_ms())
            }
            Cmd::Key { down, evdev, modifiers } => {
                crate::android::input::pass_key_event(down, evdev, modifiers)
            }
            Cmd::Text(s) => {
                // **Per character, through the same path a keystroke takes.**
                //
                // This used to call `pass_text` once with the whole string,
                // which reaches the engine but never touches Cordial's own text
                // buffer -- and the editor draws from that buffer. So the MCP
                // could type into a box, the engine would act on it (search
                // suggestions updated), and the editor showed an empty field
                // with a caret. That is not a bug in the editor; it is this
                // command bypassing the thing the editor reads.
                //
                // It also meant `cordial_text` could not exercise the
                // per-keystroke path at all, so an agent testing text entry
                // through the MCP was testing a paste and reporting on typing.
                // `handle` here is the **GameActivity** handle, which is what
                // `script_type` wants -- the handle the pump was given and
                // passes to `apply_queued`. Handing it the *focused textbox*
                // handle instead segfaulted the client on the first keystroke,
                // silently, with no panic and the log ending mid-`pass_key_event`.
                crate::android::input::script_type(handle, &s, now_ms());
            }
            Cmd::Scroll { x, y, detents } => {
                crate::android::input::wheel(handle, x, y, 0.0, detents, now_ms())
            }
            Cmd::Fullscreen(on) => crate::android::backend_set_fullscreen(on),
            Cmd::Focus(focus_in) => {
                if let Some(w) = crate::android::x11_window::current() {
                    w.devctl_focus(handle, focus_in);
                }
            }
            Cmd::XKey { down, keycode, state } => {
                if let Some(w) = crate::android::x11_window::current() {
                    w.devctl_xkey(handle, down, keycode, state);
                }
            }
        }
    }
    crate::android::input::clear_input_origin();
}

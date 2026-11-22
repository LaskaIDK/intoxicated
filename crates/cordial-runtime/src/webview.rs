//! Roblox's in-experience web window, and the protocol the engine drives it with.
//!
//! This is what opens when somebody taps account settings, buys Robux, or
//! follows any other link the client keeps inside itself rather than handing to
//! a browser. With nobody answering, those buttons do nothing at all — no error,
//! no window, no log line. That is the `broken_feature` shape from AGENTS.md and
//! it is the largest one Cordial has.
//!
//! ## The protocol is the engine's, and it describes itself
//!
//! `libroblox.so` exports twenty-three natives on
//! `com/roblox/protocols/webview/WebViewProtocol`. Between them they carry the
//! whole vocabulary: the protocol's name, the identifiers of the messages the
//! engine will send, and the JSON keys inside those messages.
//!
//! **Every one of them is a getter, and that is the point.** The message the
//! engine sends to open a window carries a URL under some key, and that key is
//! whatever `getUrlKey()` returns *in the build being run*. Hardcoding `"url"`
//! because that is what it is probably called produces something that works
//! until Roblox renames it, and then fails silently — the window opens with no
//! address and nobody can tell why. Reading the vocabulary out of the engine
//! cannot drift, because it is the same constant the engine matches against.
//!
//! The machinery to do that already existed. `JNILinkingProtocol` — deep links —
//! is the same shape and `native/deeplink.cpp` already has a generic "static,
//! zero-argument native returning String" shim, parameterised by class name. So
//! this module is a caller of existing code rather than new plumbing, which is
//! also why it is small.
//!
//! ## What is established and what is not
//!
//! Established, by reading the engine's exports and the dex: the class, the
//! twenty-three natives, their signatures, and — corrected here, because an
//! earlier version of this comment said the transport was untraced and that is
//! no longer true — the transport itself. `docs/analysis/webview-surface.md`
//! §"The transport, found in mocktail's bridge rather than by tracing" names it:
//! `com.roblox.universalapp.messagebus.MessageBus`, the same bus
//! `native/deeplink.cpp` already speaks for deep links. Receiving `openWindow`
//! is three calls — `getMessageId("WebView", "openWindow")` to compose the bus
//! id, `doSubscribeRaw(id, callback, false)` to subscribe, and the callback's
//! `run(String)` handed the raw JSON when the engine publishes. The callback and
//! `Connection` classes that shape needs are already registered, by
//! `native/clipboard.cpp`'s `register_clipboard_classes` — this module must not
//! register them a second time, because a second registration of the same class
//! name overwrites the first and silently breaks the clipboard subscription
//! that got there first.
//!
//! **The two blockers that used to stop here are both cleared.** The first was
//! that no call shape `intoxicated-linker-sys` exported fit `getMessageId`'s
//! descriptor, `(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;` — two
//! `String`s in, one back out. `intoxicated_linker_sys::game_activity::
//! call_static_two_strings_ret_string` now exists for exactly that shape. The
//! second was that `native/clipboard.cpp`'s subscribe machinery held one
//! callback and one `Connection` in module-level globals, so a second
//! subscriber would not add a subscription, it would silently overwrite
//! clipboard's. That file's `cordial_messagebus_subscribe` is now keyed by
//! message id, in a map, so [`arm`] below and clipboard's own `arm` in
//! `crate::android::clipboard` each get a `Subscription` of their own. Neither
//! of those changes is this module's to make — this module is the first
//! caller of both, not the place either was fixed.
//!
//! [`find_bus_natives`] and [`report_bus_natives`] stay as an early
//! diagnostic: they run from `load.rs` before `nativeRetryInit`, while there is
//! not yet an app bridge for anything to subscribe against. [`arm`] does the
//! real work — `getMessageId`, then `doSubscribeRaw`, then a first read of
//! `Connection.isConnected` — and is called later, once the AGDK handle
//! exists, the same distinction clipboard's own `arm` draws against
//! `looper::pump`.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::OnceLock;

/// The class the whole protocol hangs off.
pub const CLASS: &str = "com/roblox/protocols/webview/WebViewProtocol";

/// `com/roblox/universalapp/messagebus/MessageBus`, named once here for the
/// close-handshake calls below. `deeplink.rs` keeps its own copy of the same
/// literal (`BUS`) rather than importing this one, because that module
/// predates this one and the two have no dependency on each other worth
/// creating for one shared string.
const BUS: &str = "com/roblox/universalapp/messagebus/MessageBus";

/// The getters worth reading, by the native symbol that answers each.
///
/// Not every export is here: the two `getFFlag...` natives return `boolean`
/// rather than `String` and need a different call shape, and
/// `signalJavascriptCallback` takes arguments and is not a getter at all. Those
/// are left for when there is something to say with them, rather than called to
/// make a list look complete.
const STRING_GETTERS: &[(&str, &str)] = &[
    ("protocol", "getProtocolName"),
    // Message identifiers: what the engine will ask for.
    ("open-window", "getOpenWindowId"),
    ("close-window", "getCloseWindowId"),
    ("mutate-window", "getMutateWindowId"),
    ("handle-window-close", "getHandleWindowCloseId"),
    ("is-available", "getIsAvailableId"),
    // Payload keys: where to find things inside a message.
    ("key:url", "getUrlKey"),
    ("key:title", "getTitleKey"),
    ("key:window-type", "getWindowTypeKey"),
    ("key:search-params", "getSearchParamsKey"),
    ("key:search-type", "getSearchTypeKey"),
    ("key:is-visible", "getIsVisibleKey"),
    ("key:hide-header", "getHideHeaderKey"),
    ("key:back-button-visible", "getBackButtonVisibleKey"),
    ("key:show-domain-as-title", "getShowDomainAsTitleKey"),
    ("key:available", "getAvailableKey"),
];

/// A getter's answer, or why it could not be had.
pub struct Vocabulary {
    pub entries: Vec<(&'static str, String)>,
    pub missing: Vec<&'static str>,
}

/// Read the protocol's vocabulary out of the running engine.
///
/// `symbol` resolves a JNI native by name — the same lookup `load.rs` already
/// does for every other engine entry point. A getter that is not exported is
/// recorded rather than treated as fatal: Roblox adds and removes these between
/// builds, and one missing name is a fact worth printing, not a reason to
/// abandon the other fifteen.
pub fn read_vocabulary(mut symbol: impl FnMut(&str) -> Option<*mut c_void>) -> Vocabulary {
    let mut entries = Vec::new();
    let mut missing = Vec::new();
    for (label, getter) in STRING_GETTERS {
        let name = format!("Java_com_roblox_protocols_webview_WebViewProtocol_{getter}");
        match symbol(&name) {
            Some(f) => match intoxicated_linker_sys::game_activity::call_static_ret_string(f, CLASS) {
                Ok(v) => entries.push((*label, v)),
                // A getter that is exported and then fails is a different fact
                // from one that is absent, and conflating them would hide it.
                Err(e) => entries.push((*label, format!("<error: {e}>"))),
            },
            None => missing.push(*getter),
        }
    }
    Vocabulary { entries, missing }
}

/// Print what was read.
///
/// Verbose on purpose. This is the only record of what the protocol's names are
/// in a given build, and the next piece of work — receiving a message — cannot
/// start without it.
pub fn report(v: &Vocabulary) {
    if v.entries.is_empty() && v.missing.is_empty() {
        println!("  webview: WebViewProtocol is not exported by this build");
        return;
    }
    println!("  webview: protocol vocabulary, read from the engine");
    for (label, value) in &v.entries {
        println!("    {label:<26} {value}");
    }
    if !v.missing.is_empty() {
        println!("    not exported by this build: {}", v.missing.join(", "));
    }
}

/// The two `com/roblox/universalapp/messagebus/MessageBus` natives that
/// receiving `openWindow` needs, found or not, by the same symbol lookup
/// [`read_vocabulary`] already uses.
pub struct BusNatives {
    pub get_message_id: bool,
    pub do_subscribe_raw: bool,
}

/// Resolve `MessageBus.getMessageId` and `MessageBus.doSubscribeRaw`.
///
/// Finding a native and being able to call it are different facts —
/// `getMessageId` is found by every build that has ever been run against this
/// module, and it is still not called. See the module doc for why.
pub fn find_bus_natives(mut symbol: impl FnMut(&str) -> Option<*mut c_void>) -> BusNatives {
    BusNatives {
        get_message_id: symbol("Java_com_roblox_universalapp_messagebus_MessageBus_getMessageId")
            .is_some(),
        do_subscribe_raw: symbol(
            "Java_com_roblox_universalapp_messagebus_MessageBus_doSubscribeRaw",
        )
        .is_some(),
    }
}

/// Print what [`find_bus_natives`] found. This runs before `nativeRetryInit`,
/// while the app bridge that `doSubscribeRaw` needs to call into does not
/// exist yet — so finding both natives here is a fact worth logging, not
/// grounds to subscribe from this spot. [`arm`] is the call that actually
/// subscribes, made later once there is a bridge to subscribe against.
pub fn report_bus_natives(n: &BusNatives) {
    println!(
        "  webview: MessageBus.getMessageId exported: {}",
        n.get_message_id
    );
    println!(
        "  webview: MessageBus.doSubscribeRaw exported: {}",
        n.do_subscribe_raw
    );
    if n.get_message_id && n.do_subscribe_raw {
        println!("  webview: both natives are present; openWindow is subscribed later, from arm()");
    }
}

// -------------------------------------------------------------- subscribing
//
// `native/clipboard.cpp` carries the C++ half of this: `RawCallback` and
// `Connection` are classes it registers once for the whole process (never
// again here — see that file's header for the second-registration bug that
// already happened once), and `cordial_messagebus_subscribe` keeps one
// `Subscription` per message id in a map, so this subscription and
// clipboard's own live independently. Declared again here, rather than made
// `pub` in `crate::android::clipboard` and imported, because that file is off
// limits to edit for this change and an `extern "C"` block naming symbols the
// linker already provides is not a second definition of anything — both
// modules are just callers of the same three C++ functions.
unsafe extern "C" {
    fn cordial_messagebus_subscribe(
        f: *mut c_void,
        message_id: *const c_char,
        sink: Option<extern "C" fn(*const c_char)>,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    fn cordial_messagebus_connection_ptr(message_id: *const c_char) -> i64;
    fn cordial_messagebus_is_connected(
        f: *mut c_void,
        ptr: i64,
        out_connected: *mut c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
}

fn take_err(err: Vec<u8>) -> String {
    let end = err.iter().position(|&b| b == 0).unwrap_or(err.len());
    String::from_utf8_lossy(&err[..end]).into_owned()
}

// --------------------------------------------------------------- user agent
//
// `native/init_params.cpp`'s `build_user_agent` is what fills
// `InitParams.userAgent` -- the string the engine's own HTTP client sends.
// `cordial_build_user_agent` hands the identical bytes out to Rust, so
// `NativeGLInterface.setWebviewUserAgent` (`load.rs`'s call, beside the
// other `NativeGLInterface` calls) can present the same client the engine
// already told the server it was, rather than a second, Rust-side
// recomputation that could silently drift from it.

unsafe extern "C" {
    fn cordial_build_user_agent(buf: *mut c_char, n: usize) -> usize;
}

/// The exact `User-Agent` `InitParams.userAgent` was built with.
///
/// `None` only if the string somehow does not fit a buffer four times the
/// size of `build_user_agent`'s own 512-byte `snprintf` target, or is not
/// valid UTF-8 -- neither of which that function's fixed format string and
/// numeric/ASCII fields can produce. A real failure here is worth seeing
/// rather than silently falling back to no User-Agent at all, which is why
/// this returns `Option` instead of an empty string on error.
pub fn user_agent() -> Option<String> {
    let mut buf = vec![0u8; 2048];
    // SAFETY: `cordial_build_user_agent` is statically linked into this
    // binary via `cordial_jni_shim` (native/init_params.cpp); the buffer
    // outlives the call.
    let len = unsafe { cordial_build_user_agent(buf.as_mut_ptr() as *mut c_char, buf.len()) };
    if len == 0 || len >= buf.len() {
        return None;
    }
    std::str::from_utf8(&buf[..len]).ok().map(str::to_string)
}

// ------------------------------------------------------------- opening it
//
// Everything above this point receives the message. What follows turns the
// JSON into a request the presenter `load.rs` installs can act on (it hands
// the URL to the browser; there is no in-client web view) -- see
// [`set_presenter`].

/// The JSON keys this build's engine uses for an `openWindow` message.
///
/// Read from [`read_vocabulary`] rather than hardcoded, for the reason that
/// function's own doc gives: a literal `"url"` is a guess that holds until
/// Roblox renames the field, and then fails by opening a window with an
/// empty address and no explanation. [`OpenWindowKeys::from_vocabulary`] is
/// the only constructor, so a caller cannot assemble one from guessed
/// strings by accident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindowKeys {
    pub url: String,
    pub title: String,
    pub hide_header: String,
    pub back_button_visible: String,
    pub show_domain_as_title: String,
}

impl OpenWindowKeys {
    /// Pull the five keys `openWindow` needs out of a vocabulary already read
    /// from the running engine. `Err` names every getter that was missing
    /// rather than the first one, because a build missing several of these is
    /// a different fact from a build missing one, and the difference is worth
    /// seeing in a single log line rather than one `arm()` retry at a time.
    pub fn from_vocabulary(v: &Vocabulary) -> Result<Self, Vec<&'static str>> {
        let get = |label: &'static str| {
            v.entries.iter().find(|(l, _)| *l == label).map(|(_, value)| value.clone())
        };
        let fields: [(&'static str, Option<String>); 5] = [
            ("key:url", get("key:url")),
            ("key:title", get("key:title")),
            ("key:hide-header", get("key:hide-header")),
            ("key:back-button-visible", get("key:back-button-visible")),
            ("key:show-domain-as-title", get("key:show-domain-as-title")),
        ];
        let missing: Vec<&'static str> =
            fields.iter().filter(|(_, v)| v.is_none()).map(|(label, _)| *label).collect();
        if !missing.is_empty() {
            return Err(missing);
        }
        Ok(OpenWindowKeys {
            url: fields[0].1.clone().expect("checked above"),
            title: fields[1].1.clone().expect("checked above"),
            hide_header: fields[2].1.clone().expect("checked above"),
            back_button_visible: fields[3].1.clone().expect("checked above"),
            show_domain_as_title: fields[4].1.clone().expect("checked above"),
        })
    }
}

/// An `openWindow` request, parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindowRequest {
    pub url: String,
    pub title: Option<String>,
    pub hide_header: bool,
    pub back_button_visible: bool,
    pub show_domain_as_title: bool,
}

/// Parse one `openWindow` payload against this build's own key names.
///
/// `url` is the one field a window cannot open without, so a payload missing
/// it — or carrying it empty — is refused outright rather than opening a
/// blank window that says nothing about why. The three booleans default to
/// `false` when absent: a flag the engine did not send is a flag Cordial
/// should not invent an opinion about.
pub fn parse_open_window(json: &str, keys: &OpenWindowKeys) -> Result<OpenWindowRequest, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("openWindow payload is not JSON: {e}"))?;
    let object = value.as_object().ok_or_else(|| "openWindow payload is not a JSON object".to_string())?;
    let url = object
        .get(&keys.url)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("openWindow payload has no non-empty {:?} field", keys.url))?;
    let flag = |key: &str| object.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
    Ok(OpenWindowRequest {
        url: url.to_string(),
        title: object.get(&keys.title).and_then(|v| v.as_str()).map(str::to_string),
        hide_header: flag(&keys.hide_header),
        back_button_visible: flag(&keys.back_button_visible),
        show_domain_as_title: flag(&keys.show_domain_as_title),
    })
}

/// What actually presents a parsed request, installed once by `load.rs`'s
/// `install_webview_presenter` right after [`arm`]. It hands the URL to the
/// user's browser. [`dev_trigger_open_window`] exists because an `openWindow`
/// message from the engine needs a click nobody could produce without one.
type Presenter = dyn Fn(OpenWindowRequest) + Send + Sync;
static PRESENTER: OnceLock<std::sync::Arc<Presenter>> = OnceLock::new();

/// Install the presenter [`on_open_window`] hands parsed requests to. See
/// that type's doc for what a presenter has to do and why nothing here
/// installs one. Only the first call takes effect — later ones are reported,
/// not silently dropped, because two presenters racing to open the same
/// request is a bug worth seeing rather than one that quietly resolves itself
/// in whichever order closures happened to run.
pub fn set_presenter(f: impl Fn(OpenWindowRequest) + Send + Sync + 'static) {
    if PRESENTER.set(std::sync::Arc::new(f)).is_err() {
        println!("  webview: set_presenter called twice; the first presenter installed is the one in effect");
    }
}

/// Synthesise the one message nobody could produce by clicking: drive the
/// installed presenter directly with `url`, bypassing the engine, the message
/// bus and `parse_open_window` entirely.
///
/// **Why this exists at all.** `openWindow` needs a real click in signed-in
/// UI — the server browser, account settings, a purchase flow — and this
/// project's own rule against synthesising input at the compositor (AGENTS.md
/// "Two practical cautions") rules out faking that click from outside
/// Cordial. It does not rule out calling Cordial's own code path directly,
/// the same distinction that section draws for `input::pass_key_event`: this
/// is that, aimed at the presenter instead of the input queue. Called from
/// exactly one place, `load.rs`, guarded by the `CORDIAL_WEBVIEW_TEST`
/// environment variable — see that call site's own comment for why it must
/// stay off by default and out of the ordinary path.
///
/// **What is bypassed and what is not.** `parse_open_window` and its key
/// vocabulary are skipped, because there is no real JSON payload to parse —
/// the caller already has a URL as a Rust `String`. What is *not* skipped is
/// everything downstream of a real parse: the presenter this hands off to is
/// the identical closure `install_webview_presenter` installed, so a URL goes
/// through the same `urlopen` gate a real message's would.
///
/// `title`, `back_button_visible` and `show_domain_as_title` are set rather
/// than left at the parser's `false` default so the window this produces is
/// visibly a synthesised one in a screenshot — a plain header with no domain
/// shown would be indistinguishable from a real request that simply asked for
/// that chrome, and the whole point of a diagnostic is that it not be mistaken
/// for the thing it is standing in for.
pub fn dev_trigger_open_window(url: String) {
    match PRESENTER.get() {
        Some(present) => present(synthetic_open_window_request(url)),
        None => println!(
            "[webview] CORDIAL_WEBVIEW_TEST set, but no presenter is installed yet; nothing to \
             drive"
        ),
    }
}

/// The request [`dev_trigger_open_window`] hands to the presenter. Split out
/// so the shape can be pinned by a test without touching the process-global
/// `PRESENTER` — see `set_presenter_keeps_the_first_installation`'s own
/// comment for why that static is exercised by exactly one test.
fn synthetic_open_window_request(url: String) -> OpenWindowRequest {
    OpenWindowRequest {
        url,
        title: Some("CORDIAL_WEBVIEW_TEST".to_string()),
        hide_header: false,
        back_button_visible: true,
        show_domain_as_title: true,
    }
}

static KEYS: OnceLock<OpenWindowKeys> = OnceLock::new();

static CONNECTION: AtomicI64 = AtomicI64::new(0);
static IS_CONNECTED_NATIVE: OnceLock<usize> = OnceLock::new();

/// The sink `cordial_messagebus_subscribe` calls when the engine publishes
/// `openWindow`.
///
/// Runs on whichever thread the engine published from, same as clipboard's
/// `on_payload`. Parsing is safe there — it touches no GTK object, only
/// `serde_json` — but presenting the result is not, which is why the parsed
/// request is handed to whatever [`set_presenter`] installed rather than
/// acted on directly here.
///
/// **The URL itself is never printed**, only its scheme and host, because a
/// Roblox web-view URL can carry a one-time authentication ticket in its query
/// string (`docs/analysis/webview-surface.md` §4's rule, applied here).
fn scheme_and_host(url: &str) -> (&str, &str) {
    let Some((scheme, rest)) = url.split_once("://") else {
        return ("none", "none");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Never the userinfo, which is a credential.
    let host = authority.rsplit('@').next().unwrap_or("");
    (scheme, host)
}

extern "C" fn on_open_window(json: *const c_char) {
    if json.is_null() {
        println!("[webview] openWindow published with a null payload");
        return;
    }
    // SAFETY: the C side passes a NUL-terminated string that outlives the
    // call.
    let bytes = unsafe { CStr::from_ptr(json) }.to_bytes();
    let Ok(json) = std::str::from_utf8(bytes) else {
        println!("[webview] openWindow message arrived: {} bytes, not valid UTF-8", bytes.len());
        return;
    };
    let Some(keys) = KEYS.get() else {
        println!(
            "[webview] openWindow message arrived: {} bytes, but this build's key vocabulary was \
             never read (arm() must run first, and must find getUrlKey and friends)",
            bytes.len()
        );
        return;
    };
    match parse_open_window(json, keys) {
        Ok(request) => {
            let (scheme, host) = scheme_and_host(&request.url);
            println!(
                "[webview] openWindow message arrived: {} bytes, host {host} (scheme {scheme}), \
                 hideHeader {}, backButtonVisible {}, showDomainAsTitle {}",
                bytes.len(),
                request.hide_header,
                request.back_button_visible,
                request.show_domain_as_title,
            );
            match PRESENTER.get() {
                Some(present) => present(request),
                None => println!(
                    "[webview] no presenter installed; nothing will render this window. See \
                     `set_presenter`'s doc in this module for the one remaining call site."
                ),
            }
        }
        Err(reason) => {
            println!("[webview] openWindow message arrived: {} bytes, but could not be parsed: {reason}", bytes.len());
        }
    }
}

/// Subscribe to the engine's `openWindow` message.
///
/// Three calls, each depending on the last having worked: `getMessageId`
/// composes the bus id the way the engine itself would look it up rather than
/// guessing at a constant that changes between builds (see the module doc on
/// [`read_vocabulary`]); `doSubscribeRaw` installs [`on_open_window`] through
/// the callback class `native/clipboard.cpp`'s `register_clipboard_classes`
/// already registered; `Connection.isConnected` is the only honest way to say
/// the subscription is live rather than merely attempted without throwing.
///
/// `symbol` is the same JNI-native lookup `load.rs` already threads through
/// [`read_vocabulary`] and [`find_bus_natives`]. Call this once the AGDK
/// handle exists and the app bridge has started — the same point
/// `android::clipboard::arm` is called from, for the same reason: the bus has
/// to exist before anything can subscribe to it, and this module cannot reach
/// `looper::pump` to add itself there, so `load.rs` calls this directly,
/// right before it hands control to that pump.
pub fn arm(mut symbol: impl FnMut(&str) -> Option<*mut c_void>) {
    // Called first and unconditionally, because it is a lifecycle call on
    // this protocol rather than a step in either direction below. The
    // zero-argument shape is not a guess: the dex's own `method_ids`/
    // `proto_ids` tables declare `initializeAndroidWebViewProtocol()V` —
    // read directly out of the shipping APK the way `docs/analysis/
    // webview-surface.md` reads every other prototype in this file, not
    // inferred from the naming convention the way an earlier version of this
    // comment had to. **Whether calling it is required is still not
    // established** — `openWindow` subscribes and fires without this ever
    // having been called (confirmed live, screenshot in hand), which is
    // evidence it is not a precondition for that half of the protocol. It is
    // attempted anyway because the maintainer's report named it as the first
    // thing to rule out for the half that is broken, and now that the shape
    // is confirmed rather than assumed, there is no argument-list risk left
    // in trying it.
    match symbol(
        "Java_com_roblox_protocols_webview_WebViewProtocol_initializeAndroidWebViewProtocol",
    ) {
        Some(f) => match intoxicated_linker_sys::game_activity::protocol_init(f, CLASS) {
            Ok(()) => println!("  webview: initializeAndroidWebViewProtocol ok"),
            Err(e) => println!("  webview: initializeAndroidWebViewProtocol failed: {e}"),
        },
        None => println!(
            "  webview: initializeAndroidWebViewProtocol is not exported by this build"
        ),
    }

    let vocabulary = read_vocabulary(&mut symbol);
    match OpenWindowKeys::from_vocabulary(&vocabulary) {
        Ok(keys) => {
            if KEYS.set(keys).is_err() {
                println!("  webview: arm() called twice; keeping the first build's key vocabulary");
            }
        }
        Err(missing) => println!(
            "  webview: this build is missing {} of openWindow's key getters ({}); a message will \
             arrive and cannot be parsed until they are",
            missing.len(),
            missing.join(", ")
        ),
    }
    let get = |label: &str| {
        vocabulary
            .entries
            .iter()
            .find(|(l, _)| *l == label)
            .map(|(_, v)| v.clone())
    };
    let (Some(protocol), Some(open_window_id)) = (get("protocol"), get("open-window")) else {
        println!(
            "  webview: cannot subscribe to openWindow without getProtocolName and \
             getOpenWindowId (see the vocabulary reported above)"
        );
        return;
    };

    let Some(get_message_id) =
        symbol("Java_com_roblox_universalapp_messagebus_MessageBus_getMessageId")
    else {
        println!("  webview: MessageBus.getMessageId is not exported; not subscribing");
        return;
    };
    let bus_id = match intoxicated_linker_sys::game_activity::call_static_two_strings_ret_string(
        get_message_id,
        BUS,
        &protocol,
        &open_window_id,
    ) {
        Ok(id) => id,
        Err(e) => {
            println!("  webview: getMessageId({protocol:?}, {open_window_id:?}) failed: {e}");
            return;
        }
    };

    let Some(do_subscribe_raw) =
        symbol("Java_com_roblox_universalapp_messagebus_MessageBus_doSubscribeRaw")
    else {
        println!(
            "  webview: MessageBus.doSubscribeRaw is not exported; openWindow will do nothing"
        );
        return;
    };
    let Ok(id) = CString::new(bus_id.clone()) else {
        println!("  webview: the bus id getMessageId returned has a NUL in it: {bus_id:?}");
        return;
    };
    let mut err = vec![0u8; 512];
    // SAFETY: `do_subscribe_raw` resolved under its own name, so it is the
    // native `cordial_messagebus_subscribe` expects; every buffer outlives
    // the call.
    let rc = unsafe {
        cordial_messagebus_subscribe(
            do_subscribe_raw,
            id.as_ptr(),
            Some(on_open_window),
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc != 0 {
        println!("  webview: doSubscribeRaw failed: {}", take_err(err));
        return;
    }
    // SAFETY: reads a value the subscribe call above stored, keyed by the
    // same message id.
    let ptr = unsafe { cordial_messagebus_connection_ptr(id.as_ptr()) };
    CONNECTION.store(ptr, Ordering::Relaxed);
    if let Some(f) = symbol("Java_com_roblox_universalapp_messagebus_Connection_isConnected") {
        let _ = IS_CONNECTED_NATIVE.set(f as usize);
    }
    match connected() {
        Some(true) => println!(
            "  webview: subscribed to {bus_id} ({protocol}.{open_window_id}); the bus says it \
             is live"
        ),
        Some(false) => println!(
            "  webview: subscribed to {bus_id}, but the bus says the connection is not live"
        ),
        None => println!(
            "  webview: subscribed to {bus_id}; nothing here can confirm it (no Connection came \
             back)"
        ),
    }
}

/// What `Connection.isConnected` says about the subscription, or `None` when
/// there is nothing to ask about. Mirrors `android::clipboard::connected`.
fn connected() -> Option<bool> {
    let ptr = CONNECTION.load(Ordering::Relaxed);
    let f = *IS_CONNECTED_NATIVE.get()? as *mut c_void;
    if ptr == 0 {
        return None;
    }
    let mut out: c_int = -1;
    let mut err = vec![0u8; 256];
    // SAFETY: the native resolved under its own name; the buffers outlive the call.
    let rc = unsafe {
        cordial_messagebus_is_connected(
            f,
            ptr,
            &mut out as *mut c_int,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    (rc == 0).then_some(out != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The symbol names are built by concatenation, and a typo in the prefix
    /// would make every lookup miss at once and read as "the build does not
    /// export this" rather than as a bug here.
    #[test]
    fn getter_symbols_are_spelled_the_way_the_engine_exports_them() {
        let mut asked = Vec::new();
        let _ = read_vocabulary(|name| {
            asked.push(name.to_string());
            None
        });
        assert_eq!(asked.len(), STRING_GETTERS.len());
        assert!(asked.contains(
            &"Java_com_roblox_protocols_webview_WebViewProtocol_getUrlKey".to_string()
        ));
        assert!(asked.contains(
            &"Java_com_roblox_protocols_webview_WebViewProtocol_getOpenWindowId".to_string()
        ));
        assert!(asked.iter().all(|n| n
            .starts_with("Java_com_roblox_protocols_webview_WebViewProtocol_")));
    }

    /// An absent getter must be reported as absent rather than as an empty
    /// answer: "this build has no `getHideHeaderKey`" and "`getHideHeaderKey`
    /// returned an empty string" would need different work, and a caller that
    /// cannot tell them apart will do the wrong one.
    #[test]
    fn a_missing_getter_is_recorded_rather_than_silently_skipped() {
        let v = read_vocabulary(|_| None);
        assert!(v.entries.is_empty());
        assert_eq!(v.missing.len(), STRING_GETTERS.len());
    }

    /// Same spelling discipline as the vocabulary getters: a typo in either
    /// symbol name would read as "this build does not export MessageBus" and
    /// send the next agent looking at the wrong build rather than at this file.
    #[test]
    fn bus_native_symbols_are_spelled_the_way_the_engine_exports_them() {
        let mut asked = Vec::new();
        let _ = find_bus_natives(|name| {
            asked.push(name.to_string());
            None
        });
        assert_eq!(asked.len(), 2);
        assert!(asked.contains(
            &"Java_com_roblox_universalapp_messagebus_MessageBus_getMessageId".to_string()
        ));
        assert!(asked.contains(
            &"Java_com_roblox_universalapp_messagebus_MessageBus_doSubscribeRaw".to_string()
        ));
    }

    /// Neither native being found must read as neither found, not as a partial
    /// or default-true answer that would let `report_bus_natives` claim
    /// something it never checked.
    #[test]
    fn missing_bus_natives_are_reported_as_missing() {
        let n = find_bus_natives(|_| None);
        assert!(!n.get_message_id);
        assert!(!n.do_subscribe_raw);
    }

    /// `arm` must bail out before touching any of the `extern "C"` functions
    /// when the vocabulary getters are not exported — a build with none of
    /// this protocol must not crash trying to subscribe to it. Nothing here
    /// should ever reach `cordial_messagebus_subscribe`, so the only failure
    /// mode this rules out is a panic or a call into unresolved FFI.
    ///
    /// This is as far as `arm` can be exercised without a running engine:
    /// every path past this point calls into `intoxicated-linker-sys` with a
    /// function pointer the callee dereferences, and a test has no real JNI
    /// environment to hand it one that would not crash. The rest of `arm` —
    /// `getMessageId` composing a bus id, `doSubscribeRaw` installing the
    /// callback, `Connection.isConnected` reporting live — is established by
    /// running the client and reading what it printed, not by a unit test.
    #[test]
    fn arm_does_nothing_when_the_vocabulary_is_not_exported() {
        arm(|_| None);
        assert!(connected().is_none(), "a bare arm() with nothing exported must not connect");
    }

    /// A stand-in vocabulary for the parsing tests below. **Not a claim about
    /// what any real build's `getUrlKey` and friends return** — nobody has
    /// run a signed-in client and watched `openWindow` fire (see this
    /// module's doc and `docs/analysis/webview-surface.md` §6, "not
    /// established"), so the true key strings are unknown here. What is
    /// tested is [`parse_open_window`]'s behaviour given *some* self-
    /// consistent vocabulary, which is everything a unit test can honestly
    /// claim without a running engine.
    fn stand_in_keys() -> OpenWindowKeys {
        OpenWindowKeys {
            url: "url".into(),
            title: "title".into(),
            hide_header: "hideHeader".into(),
            back_button_visible: "backButtonVisible".into(),
            show_domain_as_title: "showDomainAsTitle".into(),
        }
    }

    #[test]
    fn from_vocabulary_reads_every_key_by_its_label() {
        let v = Vocabulary {
            entries: vec![
                ("key:url", "u".into()),
                ("key:title", "t".into()),
                ("key:hide-header", "hh".into()),
                ("key:back-button-visible", "bbv".into()),
                ("key:show-domain-as-title", "sdat".into()),
            ],
            missing: Vec::new(),
        };
        let keys = OpenWindowKeys::from_vocabulary(&v).expect("all five present");
        assert_eq!(keys.url, "u");
        assert_eq!(keys.title, "t");
        assert_eq!(keys.hide_header, "hh");
        assert_eq!(keys.back_button_visible, "bbv");
        assert_eq!(keys.show_domain_as_title, "sdat");
    }

    /// Every missing getter must be named, not just the first — see the
    /// function's own doc for why a partial vocabulary is a different fact
    /// from a single hole in it.
    #[test]
    fn from_vocabulary_names_every_missing_getter() {
        let v = Vocabulary { entries: vec![("key:url", "u".into())], missing: Vec::new() };
        let missing = OpenWindowKeys::from_vocabulary(&v).unwrap_err();
        assert_eq!(missing.len(), 4);
        assert!(!missing.contains(&"key:url"));
        assert!(missing.contains(&"key:title"));
    }

    /// A constructed payload shaped like a real `openWindow` message under
    /// `stand_in_keys()` — **not a captured one**. Reproducing a real one
    /// needs a click in a signed-in client, which this session could not do
    /// (AGENTS.md's caution on synthesised input, and the task's own
    /// instruction not to sign in). The one real observation on record is a
    /// log line reading "90 bytes" with no field-level content in it, so
    /// this cannot even be checked against that shape beyond order of
    /// magnitude. It is included because it is the honest version of what
    /// was asked for, not a stand-in for the real thing.
    #[test]
    fn a_constructed_open_window_payload_parses() {
        let json = r#"{"url":"https://www.roblox.com/games/mock","hideHeader":false}"#;
        // Recorded rather than asserted to a specific figure: the point is
        // that this is the same order of magnitude as the one real capture
        // ("90 bytes"), not that it reproduces it.
        assert!(json.len() > 40 && json.len() < 200, "payload should be a small JSON object, was {} bytes", json.len());
        let request = parse_open_window(json, &stand_in_keys()).expect("a well-formed payload parses");
        assert_eq!(request.url, "https://www.roblox.com/games/mock");
        assert!(!request.hide_header);
        assert!(!request.back_button_visible, "absent fields default to false");
        assert!(request.title.is_none());
    }

    #[test]
    fn a_payload_with_no_url_is_refused() {
        let err = parse_open_window(r#"{"title":"Marketplace"}"#, &stand_in_keys()).unwrap_err();
        assert!(err.contains("url"), "{err}");
    }

    #[test]
    fn an_empty_url_is_refused_the_same_as_a_missing_one() {
        let err = parse_open_window(r#"{"url":""}"#, &stand_in_keys()).unwrap_err();
        assert!(err.contains("url"), "{err}");
    }

    #[test]
    fn malformed_json_is_refused_rather_than_panicking() {
        assert!(parse_open_window("not json", &stand_in_keys()).is_err());
        assert!(parse_open_window("[]", &stand_in_keys()).is_err(), "an array is not an object");
    }

    /// `set_presenter` records only the first installation, deterministically
    /// — a second one is reported rather than silently replacing or being
    /// silently ignored. Run in isolation from the other `PRESENTER` state
    /// this file's tests might otherwise race on: this is the only test that
    /// touches it, so no lock is needed beyond that.
    #[test]
    fn set_presenter_keeps_the_first_installation() {
        use std::sync::atomic::{AtomicUsize, Ordering as O};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        set_presenter(|_req| {
            CALLS.fetch_add(1, O::SeqCst);
        });
        // A second installation must not panic and must not replace the
        // first -- there is no second `CALLS` counter to prove it changed,
        // which is the point: nothing observable here should change.
        set_presenter(|_req| {
            CALLS.fetch_add(100, O::SeqCst);
        });
        if let Some(present) = PRESENTER.get() {
            present(OpenWindowRequest {
                url: "https://www.roblox.com/".into(),
                title: None,
                hide_header: false,
                back_button_visible: false,
                show_domain_as_title: false,
            });
        }
        assert_eq!(CALLS.load(O::SeqCst), 1, "the second presenter must never run");
    }

    /// `CORDIAL_WEBVIEW_TEST`'s request must carry chrome that marks it as a
    /// synthesised one -- a plain header with the domain hidden would be
    /// indistinguishable from a real request that happened to ask for the
    /// same thing, defeating the reason this diagnostic sets them at all (see
    /// `dev_trigger_open_window`'s own doc). Deliberately does not touch
    /// `PRESENTER`, so it cannot race with `set_presenter_keeps_the_first_installation`.
    #[test]
    fn the_synthetic_request_is_visibly_a_diagnostic() {
        let request = synthetic_open_window_request("https://www.roblox.com/home".to_string());
        assert_eq!(request.url, "https://www.roblox.com/home");
        assert_eq!(request.title.as_deref(), Some("CORDIAL_WEBVIEW_TEST"));
        assert!(!request.hide_header, "a hidden header would hide the fact this is synthetic");
        assert!(request.back_button_visible);
        assert!(request.show_domain_as_title, "the title bar must show the real host, not a guess");
    }
}

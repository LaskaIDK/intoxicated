//! Layered FastFlag overrides, with provenance.
//!
//! Flags come from more than one place, and each source keeps its own values so
//! that "why is this flag set to that?" has an answer. They are resolved in a
//! fixed order, lowest first, recording where every effective value came from:
//!
//! ```text
//! <profile>/flags.json                 user              (wins)
//! CORDIAL_PERFORMANCE                  performance mode
//! BUILTIN below                        built-in
//! ```
//!
//! **The user always wins.** An explicit setting is the one thing that must not
//! be overridable by a default.
//!
//! **The user's file is per profile** (ADR-013). It used to be one file at
//! `~/.config/cordial/flags.json` for the whole machine, which meant a flag set
//! while debugging something on a test account was silently still set on the
//! account someone actually plays. `migrate_legacy_user_file` moves an existing
//! one in rather than leaving it to be ignored. The file's format lives in
//! [`crate::flag_file`].
//!
//! One property matters to anything built on this, and it is not obvious:
//! `FFlag`, `FInt` and `FString` are read once during engine startup, so they
//! must be resolved *before the engine starts*. Only the `DFFlag`/`DFInt`/
//! `DFString` family is re-read while the client runs.
//!
//! **Being re-read is a cost, not a capability, and this paragraph used to read
//! as though it were the other way round.** The engine fetches Roblox's settings
//! document itself about two seconds in and applies it over the top, so a
//! `DF*` override of a key Roblox also sets is reverted to Roblox's value while
//! the client is still starting; see `client_settings::apply_overrides` for the
//! two-directional control that establishes it. The durable family is the one
//! read once. An override in either family is still worth writing — this layer
//! is how it reaches the engine at all — but a `DF*` one governs the first
//! couple of seconds and a measurement resting on it has to fall inside them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where an effective flag value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The user's own `flags.json`.
    User,
    /// Cordial's own defaults, below every other layer.
    Builtin,
    /// The engine worker-pool flags the chosen [`Performance`] mode asks for.
    ///
    /// A source of its own rather than folded into [`Source::Builtin`],
    /// because the two answer different questions and the report is read to
    /// find out why a flag has the value it has. `Builtin` means "Cordial
    /// always sets this"; this means "you chose a mode in Settings and it set
    /// this". Sitting immediately above `Builtin` and below the user, it is a
    /// default the user may still overrule -- which is right
    /// for a mode whose tables nothing on this project's hardware has
    /// measured.
    Performance,
}

impl Source {
    pub fn describe(&self) -> String {
        match self {
            Source::User => "user".into(),
            Source::Builtin => "built-in".into(),
            Source::Performance => "performance mode".into(),
        }
    }
}

/// One resolved override: the value that will be applied, and who asked for it.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub value: String,
    pub source: Source,
    /// Other sources that wanted this flag and lost, in the order they were read.
    pub overridden: Vec<(Source, String)>,
}

/// A set of overrides read from one file.
pub struct Layer {
    pub source: Source,
    pub values: BTreeMap<String, String>,
}

/// Read a flat JSON object of flag -> value.
///
/// Roblox stores every setting as a string, so booleans and numbers are
/// converted rather than refused — a config file should not require knowing
/// that. Returns `None` when the file is absent, and reports and skips when it
/// is present but malformed: a typo should not stop the client from starting.
///
/// **This conversion is not the reason an `FLog`/`DFLog` override can appear
/// to do nothing, or to silence a channel — established by experiment**
/// (`docs/analysis/flag-init.md` §22, corrected in the addendum after it).
/// Roblox's own settings document is entirely strings, and it is
/// *heterogeneous*: some logging channels are declared as a bare verbosity
/// number (`FLogNetwork = "7"`), others as a severity name with an optional
/// sub-level (`FLogAudio = "Info"`, `DFLogWebSocketTraceError = "Warning,6"`,
/// both seen directly in the cached document). Which shape a given channel
/// wants is a property of its own C++ declaration, invisible from here, and
/// this function does not try to guess it — Roblox's own document is not
/// internally consistent about it either, so guessing wrong here would be no
/// worse than guessing wrong there.
///
/// The failure mode when the wrong shape is sent looks exactly like this
/// function doing something wrong. §22 measured `FLogNativeDM` at `"1"`,
/// `"9"` and `"100"` — three bare numbers — and every one silenced a channel
/// that logs 12–30 lines when left unset, which read as "naming a channel can
/// quiet it". That does not survive a repeat with a severity name instead of
/// a number: `{"FLogNativeDM": "Verbose"}` left the channel at or above its
/// unset count (29 unset, 30 overridden, repeated), and the identical
/// override raised `FLogAppShellReporter` from 0 to 14–16 lines exactly as a
/// bare `"7"` or `"9"` already did elsewhere. So the conversion below was
/// never the fault: it passes `"7"` and `"Verbose"` through with equal
/// fidelity, which is all it should do. The engine's own parser, handed a
/// value of the wrong shape for a particular channel, fails safe to silent
/// rather than falling back to that channel's compiled default — and a
/// silenced channel is indistinguishable from a broken override unless the
/// shape is the first thing checked.
pub fn read_layer(path: &Path, source: Source) -> Option<Layer> {
    let text = std::fs::read_to_string(path).ok()?;
    let parsed: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            println!("  flags: {} is not valid JSON ({e}); ignoring", path.display());
            return None;
        }
    };
    let Some(obj) = parsed.as_object() else {
        println!("  flags: {} is not a JSON object; ignoring", path.display());
        return None;
    };
    let values = obj
        .iter()
        .map(|(k, v)| {
            let s = match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            (k.clone(), s)
        })
        .collect();
    Some(Layer { source, values })
}

/// Resolve layers into one set of effective values.
///
/// `layers` is in precedence order, lowest first, so the user's layer goes last.
/// Everything a losing layer wanted is kept on the winner rather than discarded,
/// which is what makes the result explainable afterwards.
pub fn resolve(layers: Vec<Layer>) -> BTreeMap<String, Resolved> {
    let mut out: BTreeMap<String, Resolved> = BTreeMap::new();
    for layer in layers {
        for (key, value) in layer.values {
            match out.get_mut(&key) {
                Some(existing) => {
                    let previous = std::mem::replace(&mut existing.value, value);
                    let previous_source =
                        std::mem::replace(&mut existing.source, layer.source.clone());
                    existing.overridden.push((previous_source, previous));
                }
                None => {
                    out.insert(
                        key,
                        Resolved { value, source: layer.source.clone(), overridden: Vec::new() },
                    );
                }
            }
        }
    }
    out
}

/// The user's overrides file, inside `profile_dir`.
///
/// `CORDIAL_FLAGS` still overrides it outright, which is how a one-off
/// experiment points at a file of its own. That override is global by nature —
/// it makes one file serve every profile — so it is a development switch, not a
/// supported arrangement.
pub fn user_path_in(profile_dir: &Path) -> PathBuf {
    crate::flag_file::path_in(profile_dir)
}

/// The user's overrides file for the profile this instance is running.
pub fn user_path() -> PathBuf {
    user_path_in(&crate::profile::active())
}

/// Where the user's overrides lived before they were per profile.
pub fn legacy_user_path() -> PathBuf {
    config_dir().join("cordial/flags.json")
}

/// Move a pre-existing global overrides file into `profile_dir`, once.
///
/// Same guard and the same reasoning as `profile::migrate_legacy_layout`: only
/// when the old file
/// exists and the new one does not, so it can never overwrite overrides already
/// made in this profile. Moved rather than copied, and into whichever profile
/// first goes looking, because there is no record of which profile a global
/// file was meant for — it was meant for all of them, which is the thing being
/// fixed. In practice that is `default`, where ADR-012's migration lands
/// existing storage.
pub fn migrate_legacy_user_file(profile_dir: &Path) -> Option<PathBuf> {
    let legacy = legacy_user_path();
    let target = user_path_in(profile_dir);
    if !legacy.is_file() || target.exists() {
        return None;
    }
    std::fs::create_dir_all(profile_dir).ok()?;
    match std::fs::rename(&legacy, &target) {
        Ok(()) => {
            println!(
                "  flags: moved {} to {} (ADR-013)",
                legacy.display(),
                target.display()
            );
            Some(target)
        }
        // A cross-device rename is the plausible failure. Leaving the old file
        // alone and saying so beats a half-written overrides document, which
        // would be reported as invalid JSON and ignored entirely.
        Err(e) => {
            println!(
                "  flags: could not move {} to {} ({e}); the old location is untouched",
                legacy.display(),
                target.display()
            );
            None
        }
    }
}

/// Parse the text of a user flags document. See [`crate::flag_file::parse`].
pub fn parse_user_text(text: &str) -> Result<BTreeMap<String, String>, String> {
    crate::flag_file::parse(text)
}

/// Replace the user's own `flags.json` for `profile_dir`.
pub fn write_user_layer(profile_dir: &Path, values: &BTreeMap<String, String>) -> Result<(), String> {
    crate::flag_file::write(&user_path_in(profile_dir), values)
}

fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir)
}

/// Flags Cordial sets for itself, at the bottom of the stack.
///
/// **Empty, and the reason it is empty is worth keeping.**
///
/// It briefly carried `FStringGraphicsTextureManager2DenyPattern2 = ".*"`, taken
/// from a mocktail commit titled "Another fix for low quality texture" and
/// shipped here as a default on the strength of that title plus the flag's
/// absence from Roblox's own settings document. It was marked `INFERRED`,
/// because what was established was the flag's absence and its effect on
/// mocktail — never that it improved anything here.
///
/// Denying every pattern takes the engine off TextureManager 2 and onto the
/// legacy path, which a real session confirmed: the log prints
/// `[FLog::Graphics] Using TM1`. What that cost, reported from play, was a lobby
/// that refused to render and loading that was visibly slow. TM2 is the modern
/// manager and streams textures; the legacy path does not, so a large place pays
/// twice.
///
/// **And the blurring it was meant to fix has never been seen here.** Not once,
/// by anyone, on Cordial. The entire case for the flag was another project's
/// commit title. Whatever they were fixing may be specific to their stack, or
/// may have been something else with a texture-shaped name; either way this was
/// a remedy shipped for a symptom nobody in this project had reported.
///
/// One further observation, and it is why this is not filed as "TM1 is bad":
/// fullscreening the window made the lobby render correctly *with the deny in
/// place*. That points at the viewport rather than the texture manager, so the
/// render failure and the manager may not be the same fact at all. Untangling
/// that needs a side-by-side nobody has done.
///
/// The mistake was not adopting the flag. It was making an `INFERRED` change a
/// **default**. An inference belongs behind a switch somebody chooses, where
/// being wrong costs that person an experiment; as a default it costs everybody
/// a worse client and nobody knows why. Anything added here in future should be
/// something measured on this project's own hardware, not something read off
/// another project's commit title.
///
/// The flag itself still works through the ordinary layers (the user can set
/// it in `flags.json`), so nothing is lost except the default.
///
/// ## The one entry
///
/// `FFlagUserLaunchedWithBloxstrap` is how a game finds out that the launcher
/// it is running under implements BloxstrapRPC. An experience reads it with
/// `UserSettings():IsUserFeatureEnabled("UserLaunchedWithBloxstrap")` and
/// decides whether to bother printing presence at all, so without it a game
/// that gates on it stays silent and Cordial's whole BloxstrapRPC reader has
/// nothing to read.
///
/// **It is not an engine flag.** `LaunchedWithBloxstrap` does not appear
/// anywhere in `libroblox.so`; it is a name the launcher injects and the game
/// asks about. That it can be injected at all is established rather than
/// assumed — `client_settings`'s own call table records
/// `{"applicationSettings":{"FFlagNotARealFlag":"True"}}` returning `0`, so
/// the engine takes names it does not define.
///
/// **The name is a small lie and worth saying so.** Cordial is not Bloxstrap.
/// The flag is a de-facto protocol handshake that happens to be named after
/// the launcher that invented it, in the way a User-Agent claims Mozilla
/// compatibility, and no other name exists to send. The trade is that a game
/// can now tell it is running under a third-party launcher; that is a
/// fingerprinting signal and the reason this is worth a sentence rather than
/// a silent default. It is the lowest-precedence layer, so
/// `"FFlagUserLaunchedWithBloxstrap": "False"` in `flags.json` turns it off.
///
/// **INFERRED that it takes effect.** What is established is that the flag is
/// not the engine's, that the engine accepts unknown names, and that games ask
/// for it. That a game's `IsUserFeatureEnabled` then answers true has not been
/// seen here. Bloxstrap's own RPC test place reports it on a board and is the
/// instrument; until somebody stands in it and reads YES, this entry is a
/// reasoned guess and the paragraph above about measured-not-inferred applies
/// to it as much as to anything else.
const BUILTIN: &[(&str, &str)] = &[("FFlagUserLaunchedWithBloxstrap", "True")];

/// How hard to push the engine's own worker pools, as a choice rather than a
/// default.
///
/// Roblox exposes several thread-count and pipeline flags that mocktail's
/// `src/runtime/performance_policy.cc` scales to the machine (Apache-2.0; the
/// policy shape is adapted here, not its code). They are offered as modes for
/// the reason [`BUILTIN`] gives at length: an inference belongs behind a switch
/// somebody chooses, where being wrong costs that person an experiment, rather
/// than as a default where it costs everybody a worse client and nobody knows
/// why.
///
/// **None of these are measured on this project's hardware yet.** Two of them --
/// `FIntTaskSchedulerAutoThreadLimit` and `FIntTaskSchedulerThreadMin` -- were
/// tested against CPU on 2026-08-21 and moved it not at all, but CPU is not what
/// they are for and the frame rate was never measured. Until somebody runs the
/// comparison, [`Performance::Balanced`] sets nothing and is the default, so the
/// shipped behaviour is exactly what it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Performance {
    /// Sets nothing. What Cordial has always done.
    #[default]
    Balanced,
    /// More worker threads and parallel prerender, at the cost of using more of
    /// the machine. Aimed at a desktop with cores to spare.
    Throughput,
    /// Fewer threads and a smaller physics batch, for a machine where latency
    /// matters more than throughput or where cores are scarce.
    Latency,
}

/// The flags a mode asks for, given how many *physical* cores the machine has.
///
/// Physical rather than logical, and that distinction is not pedantry: on a
/// hybrid part, sizing a render worker pool by thread count spreads work onto
/// cores that are slower per thread, which is the opposite of the intent.
///
/// **Corrected.** This used to describe the machine it was written on as "six
/// performance cores and eight efficiency cores reporting sixteen threads".
/// That part is an i7-13620H and it is 6P+**4**E: twelve threads from six
/// hyperthreaded P-cores plus four unshared E-cores, so **ten** physical cores
/// and sixteen threads. Established by walking the same sysfs topology
/// [`physical_cores`] itself reads -- `cpu0..cpu11` give core_ids 0,4,8,12,16,20
/// twice each and `cpu12..cpu15` give 24,25,26,27 once each, ten distinct
/// (package, core) pairs -- and confirmed against `lscpu`, which reports
/// `Core(s) per socket: 10` and `CPU(s): 16`.
///
/// The function was always right; only this comment was wrong, and it was wrong
/// by four cores in the direction that matters, because every mode below sizes
/// its worker pools off this number. Anyone reasoning about those tables from
/// the comment rather than from the machine was reasoning from 14.
///
/// Pure, so the table can be tested without a machine to run it on.
pub fn performance_flags(mode: Performance, physical_cores: usize) -> Vec<(String, String)> {
    let workers = physical_cores.max(1);
    let owned = |k: &str, v: String| (k.to_string(), v);
    match mode {
        Performance::Balanced => Vec::new(),
        // The async minimum is capped at three in mocktail's policy; kept,
        // because a floor that rises with core count would put a large machine's
        // async pool above what the scheduler is asked to allow.
        Performance::Throughput => vec![
            owned("FIntTaskSchedulerThreadMin", "0".into()),
            owned("FIntTaskSchedulerAsyncTasksMinimumThreadCount", workers.min(3).to_string()),
            owned("FIntTaskSchedulerAutoThreadLimit", workers.to_string()),
            owned("FIntSmoothClusterTaskQueueMaxParallelTasks", workers.to_string()),
            owned("FIntOcclusionWorkerThreadCount", workers.div_ceil(2).max(1).to_string()),
            owned("FFlagMovePrerenderV2", "True".into()),
            owned("FFlagGcInParallelWithRenderPrepare3", "True".into()),
            owned("DFIntSimMidPhaseContactPipelineBatchSize", "128".into()),
        ],
        Performance::Latency => vec![
            owned("DFIntSimMidPhaseContactPipelineBatchSize", "128".into()),
            owned("FIntTaskSchedulerThreadMin", "0".into()),
        ],
    }
}

/// The environment variable that chooses a [`Performance`] mode.
///
/// Named and passed the same way [`DEVICE_PROFILE_ENV`] and `CORDIAL_GRAPHICS`
/// are, and for the same reason all three are environment rather than a file:
/// `FInt`/`FFlag` overrides are read once during engine startup, so the mode
/// has to be settled before the process starts. Absent means the default.
pub const PERFORMANCE_ENV: &str = "CORDIAL_PERFORMANCE";

impl Performance {
    pub fn parse(text: &str) -> Option<Performance> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "balanced" => Some(Performance::Balanced),
            "throughput" => Some(Performance::Throughput),
            "latency" => Some(Performance::Latency),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Performance::Balanced => "balanced",
            Performance::Throughput => "throughput",
            Performance::Latency => "latency",
        }
    }
}

/// Which mode is in force, from [`PERFORMANCE_ENV`].
///
/// An unparseable value is reported and treated as [`Performance::Balanced`]
/// rather than silently ignored, matching `graphics::resolve` and
/// [`device_profile`]: a switch that looks set and does nothing is the failure
/// this project keeps writing rules against.
pub fn performance() -> Performance {
    let Ok(text) = std::env::var(PERFORMANCE_ENV) else {
        return Performance::Balanced;
    };
    if text.trim().is_empty() {
        return Performance::Balanced;
    }
    match Performance::parse(&text) {
        Some(m) => m,
        None => {
            println!(
                "  flags: {PERFORMANCE_ENV}={text:?} is not a performance mode; using balanced. \
                 Known: balanced, throughput, latency"
            );
            Performance::Balanced
        }
    }
}

/// The layer [`performance`]'s mode contributes, empty on `Balanced`.
///
/// **Until this existed, [`performance_flags`] had no callers at all** — the
/// table, its tests and its whole doc comment were in the tree and nothing
/// ever asked for a flag from it, so choosing a mode was not possible by any
/// route. That is the "control that reports success and does not act" shape
/// this codebase keeps finding in its own settings pages, one layer down.
fn performance_layer() -> Layer {
    let mode = performance();
    let values: BTreeMap<String, String> =
        performance_flags(mode, physical_cores()).into_iter().collect();
    if !values.is_empty() {
        println!(
            "  flags: performance mode {} sets {} flag(s) for {} physical core(s)",
            mode.label(),
            values.len(),
            physical_cores()
        );
    }
    Layer { source: Source::Performance, values }
}

/// Physical cores, counted from the kernel's own topology.
///
/// `available_parallelism` reports threads, which is the wrong number here. Each
/// CPU's `topology/core_id` is unique per physical core within a package, so the
/// distinct (package, core) pairs are the count. Falls back to the thread count
/// when `sysfs` is unreadable, which is the only honest answer available then.
pub fn physical_cores() -> usize {
    let mut seen = std::collections::BTreeSet::new();
    if let Ok(dir) = std::fs::read_dir("/sys/devices/system/cpu") {
        for entry in dir.flatten() {
            let base = entry.path().join("topology");
            let read = |name: &str| std::fs::read_to_string(base.join(name)).ok();
            if let (Some(pkg), Some(core)) =
                (read("physical_package_id"), read("core_id"))
            {
                seen.insert((pkg.trim().to_string(), core.trim().to_string()));
            }
        }
    }
    if seen.is_empty() {
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
    } else {
        seen.len()
    }
}

fn builtin_layer() -> Layer {
    Layer {
        source: Source::Builtin,
        values: BUILTIN.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
    }
}

/// Every layer, in precedence order: Cordial's own defaults first so anything
/// can overrule them, then the performance mode, then the user.
pub fn collect() -> Vec<Layer> {
    // The move happens here because this is the one path every reader of the
    // user's overrides goes through. Once per process, so a file that has
    // already moved is not re-stated in the log.
    static MIGRATED: std::sync::Once = std::sync::Once::new();
    MIGRATED.call_once(|| {
        migrate_legacy_user_file(&crate::profile::active());
    });

    let mut layers = vec![builtin_layer(), performance_layer()];
    if let Some(layer) = read_layer(&user_path(), Source::User) {
        layers.push(layer);
    }
    layers
}

/// Which device Cordial claims to be when the engine asks — the Android
/// tablet identity it has always sent, or the PC one an experiment wants to
/// try.
///
/// **Why this lives here rather than being a plain `getenv` in the C++ that
/// uses it.** `docs/analysis/flag-init.md` §13 records that mocktail — a
/// comparable third-party client — stays connected to the same place Cordial
/// is disconnected from after 60.6s with reason 304, and that mocktail
/// presents `device profile=pc-windows-11 class=pc model="Windows 11 PC"`
/// where Cordial presents an Android tablet (`native/init_params.cpp`,
/// commit 6d8c280). Whether that causes the 304 is **not established** — it
/// is a difference between a client that works and one that does not, and
/// this makes it a switch rather than a rewrite, so the experiment can be run
/// with a control in the same session.
///
/// The key follows the convention `client_settings.rs`'s `CORDIAL_KEY_PREFIX`
/// set up: a `Cordial`-prefixed name rides this module's layering for its
/// precedence and provenance, and `client_settings.rs::is_roblox_flag`
/// filters it back out before anything reaches Roblox's settings document —
/// the engine has no idea this key exists, same as `CordialGraphicsBackend`.
///
/// **The gap this does not close.** Nothing yet turns a resolved
/// `CordialDeviceProfile` into something `native/init_params.cpp` can see.
/// The C++ side is a separately-compiled translation unit with no live call
/// into this module; the one existing bridge for a comparable case —
/// `CORDIAL_ENGINE_VERSION`, set with `std::env::set_var` right before the
/// init-params call — lives in `crates/cordial-runtime/src/bin/load.rs`,
/// which this change does not touch. So today `device_profile` is reachable
/// from a `flags.json` entry and from tests, but the only thing that actually
/// reaches the engine is the environment variable [`DEVICE_PROFILE_ENV`]
/// itself, read directly by `native/init_params.cpp`'s `presenting_as_pc`.
/// Wiring `flags.json` through to it is exactly the `load.rs` change
/// described above, left for whoever owns that file next.
pub const DEVICE_PROFILE_KEY: &str = "CordialDeviceProfile";

/// The environment variable that actually reaches the engine today, read
/// directly by `native/init_params.cpp`. Named to match [`DEVICE_PROFILE_KEY`]
/// so the two are recognisably the same switch, not two different ones.
pub const DEVICE_PROFILE_ENV: &str = "CORDIAL_DEVICE_PROFILE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceProfile {
    /// The bare Roblox app token and nothing else, the shape Sober sends —
    /// `RobloxApp/<version>(GlobalDist; Cordial)`, with no `Mozilla`, no
    /// WebKit clause, no platform words and no device block.
    ///
    /// **Not the default.** It is the only one of the three that does not claim
    /// a form factor Cordial has not got, and that is an argument rather than a
    /// measurement; the default stays `PcWindows11` until a frame rate says
    /// otherwise. See
    /// `native/init_params.cpp`'s `device_identity` for the measurement that
    /// says what each identity makes roblox.com serve, and for the
    /// `WebViewUserAgent` value it was copied from.
    RobloxApp,
    /// An Android tablet: `ROBLOX Android App … Tablet Hybrid()`, plus the
    /// device block, plus `InitParams.isTablet = true`.
    ///
    /// **The only identity that asserts a mobile form factor to the engine**,
    /// through `isTablet` — which is a field the engine reads, unlike the
    /// User-Agent, whose effect on graphics tiering nothing here has
    /// established. Reach for this one when mobile-tier defaults are what is
    /// actually wanted, and measure it.
    AndroidTablet,
    /// mocktail's identity, spelled `pc-windows-11` to match its own log line
    /// verbatim rather than a name invented here. **The default, since
    /// 2026-08-20.**
    ///
    /// Worth knowing before choosing it: roblox.com reads this one as
    /// `data-app-type="uwp"` — a Microsoft Store app, which Cordial is not.
    PcWindows11,
}

impl DeviceProfile {
    pub fn parse(text: &str) -> Option<DeviceProfile> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "pc" | "pc-windows-11" | "windows" | "windows-11" => {
                Some(DeviceProfile::PcWindows11)
            }
            "roblox-app" | "app" | "roblox" => Some(DeviceProfile::RobloxApp),
            "android" | "android-tablet" | "tablet" => Some(DeviceProfile::AndroidTablet),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            DeviceProfile::RobloxApp => "roblox-app",
            DeviceProfile::AndroidTablet => "android-tablet",
            DeviceProfile::PcWindows11 => "pc-windows-11",
        }
    }
}

impl Default for DeviceProfile {
    /// **`PcWindows11` since 2026-08-20**, `AndroidTablet` before that.
    ///
    /// `RobloxApp` was added on 2026-08-22 and deliberately did **not** take
    /// the default with it: a user had already reported a tablet identity
    /// breaking PC features, and nothing has measured what the bare token does
    /// to a frame rate.
    ///
    /// This must stay in step with `device_identity()` in
    /// `native/init_params.cpp`, which is the one that actually reaches the
    /// engine -- see [`DEVICE_PROFILE_KEY`] for why the flag layer does not.
    /// Two defaults that disagree is the same drift `cordial_build_user_agent`
    /// exists to prevent, and it would be invisible: this side would report one
    /// identity in the log while the engine sent the other.
    fn default() -> Self {
        DeviceProfile::PcWindows11
    }
}

/// What the flag layers say about [`DEVICE_PROFILE_KEY`], if anything.
///
/// Split from [`device_profile`] so a test can supply a resolved map directly
/// rather than writing through the filesystem, matching how this file's other
/// tests exercise `resolve` on synthetic layers.
fn device_profile_from_resolved(resolved: &BTreeMap<String, Resolved>) -> Option<DeviceProfile> {
    resolved.get(DEVICE_PROFILE_KEY).and_then(|r| DeviceProfile::parse(&r.value))
}

/// Resolve which device identity is in force.
///
/// The environment variable wins, because it is the one thing that reliably
/// reaches `native/init_params.cpp` today (see [`DEVICE_PROFILE_KEY`]'s
/// doc for why the flag-layer path does not, yet) — checking it first rather
/// than only in C++ means a caller in this crate gets the same answer the
/// engine will. An unparseable value is reported and treated as the default
/// rather than silently ignored, matching `graphics::resolve`'s reasoning: a
/// switch that looks set but does nothing is the failure this exists to
/// avoid.
pub fn device_profile() -> DeviceProfile {
    if let Ok(text) = std::env::var(DEVICE_PROFILE_ENV) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            match DeviceProfile::parse(trimmed) {
                Some(p) => return p,
                None => {
                    // The wording and the fallback both match
                    // `native/init_params.cpp`'s `device_identity` exactly.
                    // They used to disagree -- this side fell back to
                    // android-tablet while the C++ fell back to the PC
                    // identity -- so a misspelt value produced a client whose
                    // own log named one identity while the engine was sent
                    // another. Both now name pc-windows-11 and both mean it.
                    println!(
                        "  flags: {DEVICE_PROFILE_ENV}={text:?} is not a device profile; \
                         using pc-windows-11. Known: roblox-app, android-tablet, \
                         pc-windows-11"
                    );
                    return DeviceProfile::PcWindows11;
                }
            }
        }
    }
    device_profile_from_resolved(&resolve(collect())).unwrap_or_default()
}

/// Report what was resolved, naming every conflict.
///
/// Printed rather than silent because a flag doing nothing — because something
/// else set it — is otherwise indistinguishable from a flag that had no effect.
pub fn report(resolved: &BTreeMap<String, Resolved>) {
    if resolved.is_empty() {
        return;
    }
    let conflicts: Vec<_> = resolved.iter().filter(|(_, r)| !r.overridden.is_empty()).collect();
    println!("  flags: {} override(s) applied", resolved.len());
    for (key, r) in conflicts {
        let losers = r
            .overridden
            .iter()
            .map(|(s, v)| format!("{}={v}", s.describe()))
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "  flags: {key} = {} from {} (overrides {losers})",
            r.value,
            r.source.describe()
        );
    }

}

#[cfg(test)]
pub(crate) mod tests {

    /// **Cordial tells games it speaks BloxstrapRPC, and the user can retract
    /// it.** Both halves matter. Without the flag a game that gates its
    /// presence output on it prints nothing and the whole BloxstrapRPC reader
    /// idles; and because the claim is a fingerprinting signal -- a game can
    /// tell it is under a third-party launcher -- somebody who does not want
    /// to make it must be able to say so, which works only if this sits in the
    /// lowest-precedence layer.
    #[test]
    fn the_bloxstrap_protocol_flag_is_a_default_the_user_can_overrule() {
        let builtin = super::builtin_layer();
        assert_eq!(
            builtin.values.get("FFlagUserLaunchedWithBloxstrap").map(String::as_str),
            Some("True"),
            "games gate their presence output on this"
        );

        let mut mine = std::collections::BTreeMap::new();
        mine.insert("FFlagUserLaunchedWithBloxstrap".to_string(), "False".to_string());
        let resolved = super::resolve(vec![
            builtin,
            super::Layer { source: super::Source::User, values: mine },
        ]);
        assert_eq!(
            resolved["FFlagUserLaunchedWithBloxstrap"].value, "False",
            "the user layer must win, or the default is not opt-out"
        );
    }
    use super::*;

    /// **What `flag_file` writes, the loader reads back identically.** The
    /// writer and `read_layer` are two readings of one format, and nothing else
    /// asserts that they agree.
    #[test]
    fn a_written_document_round_trips_through_the_loader() {
        let dir = std::env::temp_dir().join(format!("cordial-flags-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let values = parse_user_text(r#"{"FFlagA": "True", "DFIntB": 12}"#).unwrap();
        write_user_layer(&dir, &values).expect("write");

        let layer = read_layer(&user_path_in(&dir), Source::User).expect("read back");
        assert_eq!(layer.values, values);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `read_layer` must not prefer one value shape over another: an `FLog`
    /// channel's own type, bare number or severity name, is not something
    /// this function can see (see its doc comment). A bare digit and a
    /// severity name written as a JSON string both have to survive
    /// unchanged, or a future "helpful" normalisation could reintroduce
    /// exactly the confusion `docs/analysis/flag-init.md` §22 records.
    #[test]
    fn a_flog_channels_value_survives_whichever_shape_it_was_written_in() {
        let dir = std::env::temp_dir().join("cordial-flags-test-flog-shape");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("flags.json");
        std::fs::write(
            &path,
            r#"{"FLogNativeDM":"Verbose","FLogAppShellReporter":9,"FLogNetwork":"7"}"#,
        )
        .unwrap();

        let layer = read_layer(&path, Source::User).expect("valid JSON should read");
        assert_eq!(layer.values["FLogNativeDM"], "Verbose");
        assert_eq!(layer.values["FLogAppShellReporter"], "9");
        assert_eq!(layer.values["FLogNetwork"], "7");
    }

    fn layer(source: Source, pairs: &[(&str, &str)]) -> Layer {
        Layer {
            source,
            values: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        }
    }

    #[test]
    fn the_user_beats_a_default() {
        let r = resolve(vec![
            layer(Source::Builtin, &[("DFFlagX", "false")]),
            layer(Source::User, &[("DFFlagX", "true")]),
        ]);
        assert_eq!(r["DFFlagX"].value, "true");
        assert_eq!(r["DFFlagX"].source, Source::User);
    }

    #[test]
    fn a_losing_value_is_kept_so_the_conflict_can_be_explained() {
        let r = resolve(vec![
            layer(Source::Builtin, &[("DFFlagX", "false")]),
            layer(Source::Performance, &[("DFFlagX", "1")]),
            layer(Source::User, &[("DFFlagX", "true")]),
        ]);
        assert_eq!(
            r["DFFlagX"].overridden,
            vec![(Source::Builtin, "false".to_string()), (Source::Performance, "1".to_string())]
        );
    }

    #[test]
    fn untouched_flags_carry_no_conflict() {
        let r = resolve(vec![layer(Source::User, &[("FFlagY", "true")])]);
        assert!(r["FFlagY"].overridden.is_empty());
        assert_eq!(r["FFlagY"].source, Source::User);
    }

    #[test]
    fn the_device_profile_key_carries_the_cordial_prefix_client_settings_filters_on() {
        // client_settings.rs's `is_roblox_flag` keeps this out of Roblox's
        // settings document by checking exactly this prefix. If this constant
        // ever drifted from "Cordial", the key would silently start reaching
        // the engine's own FastFlag document instead of staying Cordial's.
        assert!(DEVICE_PROFILE_KEY.starts_with("Cordial"));
    }

    #[test]
    fn device_profile_parses_every_spelling_and_nothing_else() {
        // The empty string means "the default", and the default is the PC
        // identity -- this used to assert the tablet, which was the drift
        // against `native/init_params.cpp` that the same change fixed.
        assert_eq!(DeviceProfile::parse(""), Some(DeviceProfile::PcWindows11));
        assert_eq!(DeviceProfile::parse("android-tablet"), Some(DeviceProfile::AndroidTablet));
        assert_eq!(DeviceProfile::parse("PC-Windows-11"), Some(DeviceProfile::PcWindows11));
        assert_eq!(DeviceProfile::parse("windows"), Some(DeviceProfile::PcWindows11));
        assert_eq!(DeviceProfile::parse("roblox-app"), Some(DeviceProfile::RobloxApp));
        assert_eq!(DeviceProfile::parse(" Roblox "), Some(DeviceProfile::RobloxApp));
        assert_eq!(DeviceProfile::parse("ps5"), None);
    }

    #[test]
    fn the_default_profile_is_the_one_the_engine_gets_with_nothing_set() {
        // `native/init_params.cpp`'s `device_identity` returns PcWindows11 for
        // an absent `CORDIAL_DEVICE_PROFILE`, and this side must agree or the
        // client's own log names one identity while the engine is sent
        // another -- which is exactly what happened for unrecognised values
        // until 2026-08-22.
        assert_eq!(DeviceProfile::default(), DeviceProfile::PcWindows11);
    }

    #[test]
    fn an_absent_device_profile_flag_resolves_to_nothing_at_all() {
        // Nothing rather than a default, so the caller can tell "no layer
        // asked for an identity" from "a layer asked for the default one" --
        // `device_profile` is where the default is applied.
        let resolved = resolve(vec![layer(Source::User, &[("FFlagUnrelated", "true")])]);
        assert_eq!(device_profile_from_resolved(&resolved), None);
    }

    #[test]
    fn the_pc_identity_is_reachable_through_the_flag_layer_by_its_cordial_key() {
        let resolved =
            resolve(vec![layer(Source::User, &[(DEVICE_PROFILE_KEY, "pc-windows-11")])]);
        assert_eq!(device_profile_from_resolved(&resolved), Some(DeviceProfile::PcWindows11));
    }

    #[test]
    fn the_users_flag_file_beats_a_default_identity() {
        let resolved = resolve(vec![
            layer(Source::Builtin, &[(DEVICE_PROFILE_KEY, "pc-windows-11")]),
            layer(Source::User, &[(DEVICE_PROFILE_KEY, "android-tablet")]),
        ]);
        assert_eq!(device_profile_from_resolved(&resolved), Some(DeviceProfile::AndroidTablet));
    }

    #[test]
    fn the_environment_variable_is_the_one_that_actually_reaches_the_engine_today() {
        // Mutex'd for the same reason `scratch` is: env vars are process-wide
        // and cargo runs tests in parallel threads of the one process. Only
        // the set-variable cases are exercised here — with it unset,
        // `device_profile` falls through to `collect()`, which reads real
        // profile directories; that fallthrough is already covered without
        // touching the filesystem by `device_profile_from_resolved` above, so
        // this test never needs to depend on what happens to be on disk.
        let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());

        std::env::set_var(DEVICE_PROFILE_ENV, "pc-windows-11");
        assert_eq!(device_profile(), DeviceProfile::PcWindows11);

        std::env::set_var(DEVICE_PROFILE_ENV, "roblox-app");
        assert_eq!(device_profile(), DeviceProfile::RobloxApp);

        // An unparseable value falls back to the **default**, which is what
        // the C++ does. It used to fall back to the tablet here while
        // `device_identity` fell back to the PC identity, so `amiga-500`
        // produced a client whose log and whose engine disagreed.
        std::env::set_var(DEVICE_PROFILE_ENV, "amiga-500");
        assert_eq!(device_profile(), DeviceProfile::PcWindows11);

        std::env::remove_var(DEVICE_PROFILE_ENV);
    }

    /// `XDG_CONFIG_HOME` and `CORDIAL_FLAGS` are process-wide, and cargo runs
    /// these in parallel threads of one process. Same reasoning as `profile`'s
    /// own test mutex, which records that the unserialised version passed
    /// anyway on its first run.
    static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn scratch(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("cordial-flags-test-{tag}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::env::remove_var("CORDIAL_FLAGS");
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        (root, guard)
    }

    #[test]
    fn one_profiles_overrides_are_not_another_profiles() {
        // A flag set while debugging on a test account used to be set on the
        // account someone plays, because there was one file for the machine.
        let (root, _g) = scratch("isolation");
        let alt = root.join("profiles/alt");
        let main = root.join("profiles/main");
        std::fs::create_dir_all(&alt).unwrap();
        std::fs::create_dir_all(&main).unwrap();
        std::fs::write(user_path_in(&alt), r#"{"DFFlagDebugSomething":"true"}"#).unwrap();

        assert!(read_layer(&user_path_in(&alt), Source::User).is_some());
        assert!(
            read_layer(&user_path_in(&main), Source::User).is_none(),
            "an override made in another profile must not apply here"
        );
    }

    #[test]
    fn a_pre_existing_global_overrides_file_is_moved_into_the_profile() {
        // Leaving it to be ignored would look exactly like overrides never
        // having worked, which is a bug report about the wrong thing.
        let (root, _g) = scratch("migrate");
        let profile = root.join("profiles/default");
        std::fs::create_dir_all(&profile).unwrap();
        let legacy = legacy_user_path();
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, r#"{"FIntTaskSchedulerAutoThreadLimit":"8"}"#).unwrap();

        let moved = migrate_legacy_user_file(&profile).expect("the legacy file should have moved");
        assert_eq!(moved, user_path_in(&profile));
        assert!(!legacy.exists(), "the old file should be gone, not copied");
        let layer = read_layer(&moved, Source::User).expect("the moved file should read");
        assert_eq!(layer.values["FIntTaskSchedulerAutoThreadLimit"], "8");
    }

    #[test]
    fn migration_never_overwrites_overrides_this_profile_already_has() {
        let (root, _g) = scratch("migrate-existing");
        let profile = root.join("profiles/alt");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(user_path_in(&profile), r#"{"FIntQ":"1"}"#).unwrap();

        let legacy = legacy_user_path();
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, r#"{"FIntQ":"2"}"#).unwrap();

        assert!(migrate_legacy_user_file(&profile).is_none());
        let layer = read_layer(&user_path_in(&profile), Source::User).unwrap();
        assert_eq!(layer.values["FIntQ"], "1", "the profile's own file must win");
        assert!(legacy.exists(), "and the old file is left untouched");
    }

}

#[cfg(test)]
mod performance_tests {
    use super::*;

    #[test]
    fn balanced_changes_nothing_at_all() {
        // The default has to be a no-op until somebody measures the others,
        // or shipping this silently changes every user's client.
        assert!(performance_flags(Performance::Balanced, 8).is_empty());
        assert_eq!(Performance::default(), Performance::Balanced);
    }

    #[test]
    fn throughput_scales_with_cores_and_caps_the_async_floor() {
        let small = performance_flags(Performance::Throughput, 2);
        let big = performance_flags(Performance::Throughput, 16);
        let get = |v: &[(String, String)], k: &str| {
            v.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone()).unwrap()
        };
        assert_eq!(get(&small, "FIntTaskSchedulerAutoThreadLimit"), "2");
        assert_eq!(get(&big, "FIntTaskSchedulerAutoThreadLimit"), "16");
        // Capped at three however many cores there are.
        assert_eq!(get(&small, "FIntTaskSchedulerAsyncTasksMinimumThreadCount"), "2");
        assert_eq!(get(&big, "FIntTaskSchedulerAsyncTasksMinimumThreadCount"), "3");
    }

    #[test]
    fn a_machine_reporting_no_cores_still_gets_a_usable_number() {
        // A pool sized zero would ask the engine for no threads at all, which
        // is a worse failure than a small pool. Every *sized* pool therefore
        // floors at one.
        //
        // `FIntTaskSchedulerThreadMin` is exempt and its zero is deliberate:
        // it is a floor rather than a size, and zero means "no floor, let the
        // scheduler decide", which is what mocktail's throughput policy sets.
        // This test asserted otherwise on its first run and was wrong -- the
        // distinction between a pool size and a pool floor is exactly the kind
        // of thing a copied table loses.
        let v = performance_flags(Performance::Throughput, 0);
        for (k, val) in &v {
            if k.starts_with("FInt") && k != "FIntTaskSchedulerThreadMin" {
                assert_ne!(val, "0", "{k} sizes a pool and must not be zero");
            }
        }
        let min = v.iter().find(|(k, _)| k == "FIntTaskSchedulerThreadMin").unwrap();
        assert_eq!(min.1, "0", "the floor stays zero on purpose");
    }

    #[test]
    fn physical_cores_is_at_least_one_and_no_more_than_the_thread_count() {
        let p = physical_cores();
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        assert!(p >= 1, "{p}");
        assert!(p <= threads, "physical {p} cannot exceed threads {threads}");
    }
}

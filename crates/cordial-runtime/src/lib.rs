//! Cordial's runtime layer.
//!
//! Today this is the symbol table and the load path: it registers the Android
//! shared libraries Roblox links against as virtual libraries backed by Cordial's
//! own implementations, then loads `libroblox.so` against them with the AOSP
//! bionic linker.
//!
//! Nothing here runs Roblox yet. See docs/findings.md.

/// Window title: name, version, and which graphics API is actually in use.
///
/// Roblox links GLES2 and EGL and only `dlopen`s Vulkan, so GLES is the path
/// that has to work; naming it in the title means a screenshot says which
/// backend produced it without anyone having to ask.
pub fn window_title(backend: &str) -> String {
    format!("Intoxicated {} ({backend})", env!("CARGO_PKG_VERSION"))
}

pub mod account;
pub mod android;
pub mod bus;
pub mod cookie_jar;
pub mod deeplink;
pub mod desktop;
pub mod devctl;
pub mod engine;
pub mod engine_log;
pub mod flag_file;
pub mod flag_layers;
pub mod graphics;
pub mod linking;
pub mod net;
pub mod power;
pub mod profile;
pub mod profile_lock;
pub mod roblox_settings;
pub mod secrets;
pub mod secure_values;
pub mod bionic;
pub mod mimalloc_lib;
pub mod storage;
pub mod stub_table;
pub use stub_table as stubs;
pub mod resolve;
pub use resolve as symtab;
pub mod syscall_sites;
pub mod gap_log;
pub use gap_log as unimplemented;
pub mod webview;

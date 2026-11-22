//! Roblox's Vulkan path, interposed onto the host loader.
//!
//! Two separate problems, both visible in the engine's own log before this file
//! existed:
//!
//! ```text
//! [FLog::SurfaceController] Mode 6 failed: Unable to load Vulkan API
//! ```
//!
//! **1. The `dlopen` never reaches the host.** `libroblox.so` does not link
//! Vulkan — it is not in `DT_NEEDED` — it `dlopen`s `"libvulkan.so"` and, failing
//! that, `"libvulkan.so.1"` (see `docs/framework-api-inventory.md` §on Vulkan).
//! Both calls go through the *bionic* linker, which only knows Cordial's virtual
//! library set and has no reason to fall through to the host's `/usr/lib64`.
//! Nothing here loads a real ELF for either name: `get_instance_proc_addr_symbol`
//! is registered as a **virtual library** (see `symtab::build`), the same
//! mechanism `EMPTY_LIBRARIES` uses — bionic's `find_library` matches an
//! already-registered soname before it ever touches disk.
//!
//! **2. Even a working `dlopen` would not be enough.** The virtual library's
//! only export is `vkGetInstanceProcAddr`; every other Vulkan entry point,
//! including `vkCreateInstance` itself, is fetched *through* it — bionic's
//! `"Unable to load Vulkan API: vkCreateInstance is NULL"` message (present as a
//! second, more specific string in the binary) only fires once that dlsym-first
//! step already worked, which confirms this is how the engine bootstraps. So
//! `vk_get_instance_proc_addr` below is the entire interposition surface for
//! global-level Vulkan: every function it does not recognise by name is hostcode,
//! forwarded straight through the real loader.
//!
//! What it does recognise, and why:
//!
//! * `vkCreateAndroidSurfaceKHR` — the engine calls this and only this to get a
//!   surface. Desktop Mesa has never heard of it; on X11 it has
//!   `vkCreateXlibSurfaceKHR` instead. [`vk_create_android_surface_khr`] builds
//!   that call from Cordial's own window, `android::window::current()`: the
//!   same handles `egl_create_window_surface` substitutes for EGL in
//!   `window.rs`; see the comment there
//!   for why that translation lives with the window and not in a call-counting
//!   module. This file follows the same reasoning for Vulkan.
//! * `VK_KHR_android_surface` — the extension string that has to exist for the
//!   engine to ask for the function above at all. Mesa reports
//!   `VK_KHR_xlib_surface` under its own name;
//!   [`vk_enumerate_instance_extension_properties`] adds
//!   `VK_KHR_android_surface` to the host's real list whenever that extension
//!   is present, and [`vk_create_instance`]
//!   rewrites it back before the real `vkCreateInstance` ever sees it — the
//!   host loader must never be told to enable an extension it does not
//!   implement.
//!
//! * `vkCreateSwapchainKHR` — the engine never names a present mode it did not
//!   have to name, and the one it names is `VK_PRESENT_MODE_FIFO_KHR`, which is
//!   a hard vsync lock. [`vk_create_swapchain_khr`] offers
//!   `VK_PRESENT_MODE_MAILBOX_KHR` instead when a setting asks for it. See
//!   that function for the measurement and for why overriding what the engine
//!   asked for is defensible here and would not be for most calls.
//! * `vkAcquireNextImageKHR` -- `VK_SUBOPTIMAL_KHR` is reported as
//!   `VK_SUCCESS`; see [`vk_acquire_next_image_khr`] for the crash behind it.
//! * `vkGetPhysicalDeviceSurfacePresentModesKHR` -- asked again on NVIDIA when
//!   it fails; see [`vk_get_physical_device_surface_present_modes_khr`].
//! * ETC2/EAC, on a GPU whose driver lacks it: a fixed set of format, image
//!   and upload calls, answered by `vulkan_etc` and nowhere else.
//!
//! Everything else — every `vkCmd*`, the whole per-frame surface — is
//! untouched: once a real `VkInstance` exists, forwarding
//! `vkGetInstanceProcAddr(instance, name)` to the host is correct for any name
//! this module does not special-case, because the host's implementation *is* the
//! implementation Cordial wants.

use std::ffi::{c_char, c_ulong, c_void, CStr};
use std::sync::OnceLock;

// ------------------------------------------------------------------ layout
//
// These four structs are laid out exactly as the Vulkan specification defines
// them. Unlike the bionic/glibc boundary elsewhere in this tree, there is no
// second layout to reconcile here — Vulkan's ABI is the same struct on Android
// and on desktop Linux, which is what makes interposing it (rather than
// reimplementing it) the right shape for this problem.

#[repr(C)]
#[derive(Clone, Copy)]
struct VkInstanceCreateInfo {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    p_application_info: *const c_void,
    enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VkExtensionProperties {
    extension_name: [c_char; 256],
    spec_version: u32,
}

impl VkExtensionProperties {
    fn zeroed() -> Self {
        // SAFETY: an all-zero `VkExtensionProperties` (empty name, version 0) is
        // a valid bit pattern for every field.
        unsafe { std::mem::zeroed() }
    }

    fn named(name: &str, spec_version: u32) -> Self {
        let mut p = Self::zeroed();
        for (dst, &b) in p.extension_name.iter_mut().zip(name.as_bytes()) {
            *dst = b as c_char;
        }
        p.spec_version = spec_version;
        p
    }

    fn name_matches(&self, target: &[u8]) -> bool {
        // SAFETY: `extension_name` is always initialised (zeroed or `named`),
        // so reading it as bytes is sound regardless of where the NUL falls.
        let bytes: &[u8] =
            unsafe { std::slice::from_raw_parts(self.extension_name.as_ptr().cast(), 256) };
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(256);
        &bytes[..end] == target
    }
}

#[repr(C)]
struct VkAndroidSurfaceCreateInfoKHR {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    window: *mut c_void,
}

#[repr(C)]
struct VkXlibSurfaceCreateInfoKHR {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    dpy: *mut c_void,
    window: c_ulong,
}

/// `VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR`. Present in `vulkan_core.h`
/// unguarded (the `sType` enum is platform-independent even though the struct it
/// tags is declared behind `VK_USE_PLATFORM_XLIB_KHR`).
const VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR: i32 = 1000004000;

/// `VkExtent2D` and `VkSurfaceCapabilitiesKHR`, as
/// `vkGetPhysicalDeviceSurfaceCapabilitiesKHR` fills them in.
#[repr(C)]
#[derive(Clone, Copy)]
struct VkExtent2D {
    width: u32,
    height: u32,
}

#[repr(C)]
struct VkSurfaceCapabilitiesKHR {
    min_image_count: u32,
    max_image_count: u32,
    current_extent: VkExtent2D,
    min_image_extent: VkExtent2D,
    max_image_extent: VkExtent2D,
    max_image_array_layers: u32,
    supported_transforms: u32,
    current_transform: i32,
    supported_composite_alpha: u32,
    supported_usage_flags: u32,
}

/// `VkSwapchainCreateInfoKHR`, read and — for one field — rewritten by
/// [`vk_create_swapchain_khr`].
///
/// The two 64-bit handles are spelled `u64` rather than `*mut c_void` because
/// that is what they are: `VkSurfaceKHR` and `VkSwapchainKHR` are
/// non-dispatchable, which the specification defines as `uint64_t` on every
/// platform. It makes no difference to the ABI — both occupy eight bytes here
/// and travel in one register — but it does stop the compiler quietly agreeing
/// that a surface handle is a pointer that could be dereferenced.
#[repr(C)]
#[derive(Clone, Copy)]
struct VkSwapchainCreateInfoKHR {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    surface: u64,
    min_image_count: u32,
    image_format: i32,
    image_color_space: i32,
    image_extent: VkExtent2D,
    image_array_layers: u32,
    image_usage: u32,
    image_sharing_mode: i32,
    queue_family_index_count: u32,
    p_queue_family_indices: *const u32,
    pre_transform: u32,
    composite_alpha: u32,
    present_mode: i32,
    clipped: u32,
    old_swapchain: u64,
}

/// `VkPresentModeKHR`. Only `FIFO` is guaranteed to exist — the specification
/// requires every implementation to support it and requires nothing of the
/// other three — which is why [`vk_create_swapchain_khr`] asks the driver what
/// it has rather than assuming.
const VK_PRESENT_MODE_IMMEDIATE_KHR: i32 = 0;
const VK_PRESENT_MODE_MAILBOX_KHR: i32 = 1;
const VK_PRESENT_MODE_FIFO_KHR: i32 = 2;
const VK_PRESENT_MODE_FIFO_RELAXED_KHR: i32 = 3;

fn present_mode_name(mode: i32) -> &'static str {
    match mode {
        VK_PRESENT_MODE_IMMEDIATE_KHR => "IMMEDIATE",
        VK_PRESENT_MODE_MAILBOX_KHR => "MAILBOX",
        VK_PRESENT_MODE_FIFO_KHR => "FIFO",
        VK_PRESENT_MODE_FIFO_RELAXED_KHR => "FIFO_RELAXED",
        _ => "unknown",
    }
}

/// `VK_KHR_android_surface`'s spec version, per the Khronos extension registry.
/// Fixed at 6 since it was introduced; there is nothing to detect it against.
const ANDROID_SURFACE_SPEC_VERSION: u32 = 6;

/// The real surface extension `VK_KHR_android_surface` is substituted for.
fn real_surface_extension_name() -> &'static CStr {
    c"VK_KHR_xlib_surface"
}

const VK_SUCCESS: i32 = 0;
const VK_INCOMPLETE: i32 = 5;
const VK_ERROR_INITIALIZATION_FAILED: i32 = -3;
const VK_ERROR_EXTENSION_NOT_PRESENT: i32 = -7;
/// The two the WSI returns when the swapchain no longer matches the surface —
/// the driver's own way of saying "you are painting at the wrong size". See
/// [`report_present_result`].
const VK_SUBOPTIMAL_KHR: i32 = 1_000_001_003;
const VK_ERROR_OUT_OF_DATE_KHR: i32 = -1_000_001_004;

// -------------------------------------------------------------- host loading

/// The real entry points, resolved from the host's Vulkan loader once.
struct HostVulkan {
    get_instance_proc_addr: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    create_instance:
        unsafe extern "C" fn(*const VkInstanceCreateInfo, *const c_void, *mut *mut c_void) -> i32,
    enumerate_instance_extension_properties:
        unsafe extern "C" fn(*const c_char, *mut u32, *mut VkExtensionProperties) -> i32,
}

// Only ever read after `OnceLock` initialisation; the fields are plain function
// pointers into a library that, like every other host library this runtime
// opens, is never closed.
unsafe impl Send for HostVulkan {}
unsafe impl Sync for HostVulkan {}

static HOST: OnceLock<Option<HostVulkan>> = OnceLock::new();

fn host() -> Option<&'static HostVulkan> {
    HOST.get_or_init(load_host).as_ref()
}

extern "C" {
    // The *host* loader, not the bionic one — same reasoning as `window.rs`'s
    // X11 loading and `symtab.rs`'s `host_dlopen`: this file must reach real
    // `/usr/lib64/libvulkan.so.1`, and the bionic `dlopen` Roblox itself calls is
    // the one this module exists to answer, not to recurse through.
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}
use std::ffi::c_int;
const RTLD_NOW: c_int = 2;

fn load_host() -> Option<HostVulkan> {
    // `CORDIAL_NO_VULKAN=1` makes the host look exactly like a machine with no
    // Vulkan loader at all: `host()` returns `None`, `symtab::build` leaves both
    // virtual `libvulkan.so`/`libvulkan.so.1` sonames unregistered, and Roblox's
    // own `dlopen` fails the same way it did before this module existed — a
    // clean, deliberate fall-through to GLES. Useful on its own (forcing the
    // fallback path to test it) independent of whatever bug prompted adding it.
    //
    // Kept as its own switch even though the Graphics setting now reaches the
    // same state, because it is the control: it answers "is this the backend or
    // the setting" without going near the resolution in `crate::graphics`.
    if std::env::var_os("CORDIAL_NO_VULKAN").is_some() {
        return None;
    }

    // The Graphics setting, and the plugin layer behind it when the user left it
    // on Automatic. `GlEs` withholds the loader by the same route the switch
    // above takes — there is no separate GLES code path to select, because the
    // engine already has one and picks it when Vulkan is not there.
    if !crate::graphics::choice().backend.offers_vulkan() {
        return None;
    }

    let mut handle = std::ptr::null_mut();
    // The Linux soname first, then the Android one Roblox actually asks for —
    // either is fine to load from, since what matters is which real library
    // answers, not which name found it.
    for name in [c"libvulkan.so.1", c"libvulkan.so"] {
        // SAFETY: literal, NUL-terminated sonames; the handle is never closed.
        handle = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
        if !handle.is_null() {
            break;
        }
    }
    if handle.is_null() {
        return None;
    }

    // SAFETY: `handle` is open; the name is the Vulkan loader's own
    // documented export.
    let gipa = unsafe { dlsym(handle, c"vkGetInstanceProcAddr".as_ptr()) };
    if gipa.is_null() {
        return None;
    }
    // SAFETY: resolved from the host loader for exactly this name.
    let gipa: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void =
        unsafe { std::mem::transmute(gipa) };

    // `vkCreateInstance` and `vkEnumerateInstanceExtensionProperties` are the
    // two "global" commands Roblox needs before any `VkInstance` exists. Per
    // spec they are only guaranteed reachable through `vkGetInstanceProcAddr(
    // NULL, name)` — the Linux loader also exports them directly, but going
    // through the documented bootstrap costs nothing extra and is the same path
    // being interposed for everything else.
    // SAFETY: `gipa` came from the host loader and `instance = NULL` is its
    // documented way to ask for global commands.
    let create_instance = unsafe { gipa(std::ptr::null_mut(), c"vkCreateInstance".as_ptr()) };
    let enum_ext = unsafe {
        gipa(
            std::ptr::null_mut(),
            c"vkEnumerateInstanceExtensionProperties".as_ptr(),
        )
    };
    if create_instance.is_null() || enum_ext.is_null() {
        return None;
    }

    Some(HostVulkan {
        get_instance_proc_addr: gipa,
        // SAFETY: resolved from the host loader for exactly these names.
        create_instance: unsafe { std::mem::transmute(create_instance) },
        enumerate_instance_extension_properties: unsafe { std::mem::transmute(enum_ext) },
    })
}

// --------------------------------------------------------------- registration

/// The sonames Roblox tries, in the order it tries them (per
/// `docs/framework-api-inventory.md`). Both are registered identically —
/// whichever one bionic's `dlopen` is asked for finds the same virtual library.
pub const LIBRARY_NAMES: [&str; 2] = ["libvulkan.so", "libvulkan.so.1"];

/// The one export the virtual `libvulkan.so`/`libvulkan.so.1` libraries need.
/// `None` if the host has no Vulkan at all, in which case `symtab::build` leaves
/// both sonames unregistered and Roblox's `dlopen` fails exactly as it does
/// today — a clean fall-through to GLES, not a half-working Vulkan.
pub fn get_instance_proc_addr_symbol() -> Option<*mut c_void> {
    host().map(|_| vk_get_instance_proc_addr as *const () as *mut c_void)
}

// -------------------------------------------------------------- interposition

/// The engine's `VkInstance`, kept because instance-level commands cannot be
/// resolved without one.
///
/// Recorded here rather than in `vk_create_instance` because this function
/// sees it on every later lookup and the creation path has several returns;
/// one store on a hot-ish path is cheaper than another way to miss it. The
/// screenshot in `frame_capture` needs `vkGetPhysicalDeviceMemoryProperties`,
/// which a null instance does not resolve.
static INSTANCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

extern "C" fn vk_get_instance_proc_addr(instance: *mut c_void, name: *const c_char) -> *mut c_void {
    if !instance.is_null() {
        INSTANCE.store(instance as usize, std::sync::atomic::Ordering::Relaxed);
    }
    let Some(h) = host() else {
        return std::ptr::null_mut();
    };
    if name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: bionic's `vkGetInstanceProcAddr` contract is a NUL-terminated name.
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    // The full ordered list of names resolved here is identical between the X11
    // and Wayland runs (checked directly, byte for byte) — Roblox builds one
    // static dispatch table regardless of backend, so *which* names get
    // resolved says nothing about which ones are actually called. Do not re-add
    // a trace here; it was tried and produced no signal. What answers the
    // question is instrumenting the handful of WSI calls themselves, below.
    match bytes {
        // A `vkGetInstanceProcAddr(instance, "vkGetInstanceProcAddr")` query
        // must return itself — the spec requires it, and code that
        // self-verifies its loader this way exists.
        b"vkGetInstanceProcAddr" => vk_get_instance_proc_addr as *const () as *mut c_void,
        b"vkCreateInstance" => vk_create_instance as *const () as *mut c_void,
        b"vkEnumerateInstanceExtensionProperties" => {
            vk_enumerate_instance_extension_properties as *const () as *mut c_void
        }
        b"vkCreateAndroidSurfaceKHR" => vk_create_android_surface_khr as *const () as *mut c_void,
        // Counted, not altered. A Vulkan session leaves every GLES counter at
        // zero, so without this the graphics report cannot tell "Vulkan is
        // presenting frames" from "nothing is drawing at all".
        // Device-level entry points are normally fetched through
        // `vkGetDeviceProcAddr`, not through this function — that is the whole
        // point of the device dispatch. Intercepting only the instance getter
        // meant the present counter never incremented and a perfectly healthy
        // Vulkan session read as "nothing is drawing".
        b"vkGetDeviceProcAddr" => {
            HOST_GET_DEVICE_PROC_ADDR.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_get_device_proc_addr as *const () as *mut c_void
        }
        b"vkQueuePresentKHR" => {
            HOST_QUEUE_PRESENT.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_queue_present_khr as *const () as *mut c_void
        }
        // Interposed for its *first argument* and nothing else. Asking the
        // driver which present modes a surface supports needs a
        // `VkPhysicalDevice`, and `vkCreateSwapchainKHR` is handed a
        // `VkDevice`; this is the one call that sees both, so it is where the
        // association is recorded. See [`vk_create_device`].
        b"vkCreateDevice" => {
            HOST_CREATE_DEVICE.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_create_device as *const () as *mut c_void
        }
        // A device-level command, normally fetched through
        // `vkGetDeviceProcAddr` and peeled off there. It is answered here too
        // because `vkGetInstanceProcAddr` is required to answer for device
        // commands as well, and a client that used that route would otherwise
        // get the host's unpatched entry point and silently stay on FIFO —
        // which is exactly the class of "the switch appears to work and does
        // nothing" this file already has one comment about.
        b"vkCreateSwapchainKHR" => {
            HOST_CREATE_SWAPCHAIN.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_create_swapchain_khr as *const () as *mut c_void
        }
        // One status code changed on the way back; see
        // [`vk_acquire_next_image_khr`]. Answered here as well as in the device
        // getter for the reason `vkCreateSwapchainKHR` is.
        b"vkAcquireNextImageKHR" => {
            HOST_ACQUIRE_NEXT_IMAGE.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_acquire_next_image_khr as *const () as *mut c_void
        }
        // Asked again on NVIDIA when it fails; forwarded at once everywhere
        // else. See [`vk_get_physical_device_surface_present_modes_khr`].
        b"vkGetPhysicalDeviceSurfacePresentModesKHR" => {
            HOST_GET_PRESENT_MODES.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_get_physical_device_surface_present_modes_khr as *const () as *mut c_void
        }
        // Device-level commands the screenshot needs to see, answered here as
        // well as in the device getter for the reason `vkCreateSwapchainKHR`
        // is. See [`capture_hook`].
        b"vkDestroyDevice" | b"vkDestroySwapchainKHR" | b"vkGetDeviceQueue" | b"vkGetDeviceQueue2" => {
            // SAFETY: the host getter, called with the engine's own arguments.
            let p = unsafe { (h.get_instance_proc_addr)(instance, name) };
            let next = super::vulkan_etc::instance_hook(instance, bytes, p).unwrap_or(p);
            capture_hook(bytes, next)
        }
        // Every other name — `vkCreateDevice`, every `vkCmd*`, everything a real
        // `VkInstance` answers for once one exists — is exactly what the host
        // loader would give a native Linux Vulkan app. Forwarding unconditionally
        // is correct because `instance`, once created, is a real host
        // `VkInstance`: see `vk_create_instance`.
        //
        // The one exception is ETC2/EAC on a driver that lacks it, where
        // `vulkan_etc` answers a fixed set of names itself. It declines on any
        // instance whose GPUs all have the feature, so there this arm is the
        // plain forward it always was.
        _ => {
            // SAFETY: the host getter, called with the engine's own arguments.
            let p = unsafe { (h.get_instance_proc_addr)(instance, name) };
            super::vulkan_etc::instance_hook(instance, bytes, p).unwrap_or(p)
        }
    }
}

/// An instance-level command from the host, for `instance`.
pub(super) fn host_proc(instance: *mut c_void, name: &CStr) -> *mut c_void {
    match host() {
        // SAFETY: the host getter with a NUL-terminated name.
        Some(h) => unsafe { (h.get_instance_proc_addr)(instance, name.as_ptr()) },
        None => std::ptr::null_mut(),
    }
}

/// An instance-level command from the host, for the instance the engine
/// created. Null before there is one, which every caller treats as "cannot
/// ask" rather than as an answer.
pub(super) fn host_instance_proc(name: &CStr) -> *mut c_void {
    let mut instance = HOST_INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    if instance == 0 {
        instance = INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    }
    if instance == 0 {
        return std::ptr::null_mut();
    }
    host_proc(instance as *mut c_void, name)
}

/// The host's `vkGetDeviceProcAddr`, so device-level lookups can be forwarded
/// after the counted ones are peeled off.
static HOST_GET_DEVICE_PROC_ADDR: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

extern "C" fn vk_get_device_proc_addr(device: *mut c_void, name: *const c_char) -> *mut c_void {
    let f = HOST_GET_DEVICE_PROC_ADDR.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 || name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: resolved from the host loader for exactly this name.
    let host: extern "C" fn(*mut c_void, *const c_char) -> *mut c_void =
        unsafe { std::mem::transmute(f) };
    // SAFETY: Vulkan's contract is a NUL-terminated name.
    match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"vkQueuePresentKHR" => {
            HOST_QUEUE_PRESENT.store(host(device, name) as usize, std::sync::atomic::Ordering::Relaxed);
            vk_queue_present_khr as *const () as *mut c_void
        }
        b"vkCreateSwapchainKHR" => {
            HOST_CREATE_SWAPCHAIN
                .store(host(device, name) as usize, std::sync::atomic::Ordering::Relaxed);
            vk_create_swapchain_khr as *const () as *mut c_void
        }
        b"vkAcquireNextImageKHR" => {
            HOST_ACQUIRE_NEXT_IMAGE
                .store(host(device, name) as usize, std::sync::atomic::Ordering::Relaxed);
            vk_acquire_next_image_khr as *const () as *mut c_void
        }
        bytes @ (b"vkDestroyDevice" | b"vkDestroySwapchainKHR" | b"vkGetDeviceQueue" | b"vkGetDeviceQueue2") => {
            let p = host(device, name);
            let next = super::vulkan_etc::device_hook(device, bytes, p).unwrap_or(p);
            capture_hook(bytes, next)
        }
        bytes => {
            let p = host(device, name);
            super::vulkan_etc::device_hook(device, bytes, p).unwrap_or(p)
        }
    }
}

/// A device-level command from the host's `vkGetDeviceProcAddr`, for the
/// screenshot's own calls. Null when the getter was never resolved or the
/// driver lacks the command.
pub(super) fn host_device_proc(device: *mut c_void, name: &CStr) -> *mut c_void {
    let mut f = HOST_GET_DEVICE_PROC_ADDR.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        f = host_instance_proc(c"vkGetDeviceProcAddr") as usize;
    }
    if f == 0 || device.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: the host's `vkGetDeviceProcAddr`, with a NUL-terminated name.
    let host: extern "C" fn(*mut c_void, *const c_char) -> *mut c_void = unsafe { std::mem::transmute(f) };
    host(device, name.as_ptr())
}

// ------------------------------------------------------ screenshot hooks
//
// Four device-level commands are interposed for `frame_capture` and nothing
// else: queue lookups, so a capture's command pool is made for the family of
// the queue that presents, and the two destructions, which have to wait for a
// copy still reading the image and destroy what the capture owns before the
// device goes. Each records and forwards; none changes an argument.
// `vkDestroyDevice` forwards to whatever the getter would otherwise have
// handed out, which is `vulkan_etc`'s hook on a GPU whose ETC2 is emulated.

static NEXT_DESTROY_DEVICE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static HOST_DESTROY_SWAPCHAIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static HOST_GET_DEVICE_QUEUE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static HOST_GET_DEVICE_QUEUE2: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Our entry point for one of the four names, with `next` recorded as what it
/// forwards to. A command the driver lacks stays missing.
fn capture_hook(name: &[u8], next: *mut c_void) -> *mut c_void {
    if next.is_null() {
        return next;
    }
    let (slot, ours) = match name {
        b"vkDestroyDevice" => (&NEXT_DESTROY_DEVICE, vk_destroy_device as *const ()),
        b"vkDestroySwapchainKHR" => (&HOST_DESTROY_SWAPCHAIN, vk_destroy_swapchain_khr as *const ()),
        b"vkGetDeviceQueue" => (&HOST_GET_DEVICE_QUEUE, vk_get_device_queue as *const ()),
        b"vkGetDeviceQueue2" => (&HOST_GET_DEVICE_QUEUE2, vk_get_device_queue2 as *const ()),
        _ => return next,
    };
    slot.store(next as usize, std::sync::atomic::Ordering::Relaxed);
    ours as *mut c_void
}

extern "C" fn vk_destroy_device(device: *mut c_void, allocator: *const c_void) {
    super::frame_capture::device_destroying(device);
    let f = NEXT_DESTROY_DEVICE.load(std::sync::atomic::Ordering::Relaxed);
    if f != 0 {
        // SAFETY: the host's (or `vulkan_etc`'s) `vkDestroyDevice`.
        let f: extern "C" fn(*mut c_void, *const c_void) = unsafe { std::mem::transmute(f) };
        f(device, allocator);
    }
}

extern "C" fn vk_destroy_swapchain_khr(device: *mut c_void, swapchain: u64, allocator: *const c_void) {
    super::frame_capture::swapchain_destroying(device, swapchain);
    let f = HOST_DESTROY_SWAPCHAIN.load(std::sync::atomic::Ordering::Relaxed);
    if f != 0 {
        // SAFETY: the host's `vkDestroySwapchainKHR`.
        let f: extern "C" fn(*mut c_void, u64, *const c_void) = unsafe { std::mem::transmute(f) };
        f(device, swapchain, allocator);
    }
}

extern "C" fn vk_get_device_queue(device: *mut c_void, family: u32, index: u32, queue: *mut *mut c_void) {
    let f = HOST_GET_DEVICE_QUEUE.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return;
    }
    // SAFETY: the host's `vkGetDeviceQueue`, with the engine's arguments.
    let f: extern "C" fn(*mut c_void, u32, u32, *mut *mut c_void) = unsafe { std::mem::transmute(f) };
    f(device, family, index, queue);
    if !queue.is_null() {
        // SAFETY: the driver has just written the handle.
        super::frame_capture::queue_obtained(device, family, unsafe { *queue });
    }
}

extern "C" fn vk_get_device_queue2(device: *mut c_void, info: *const c_void, queue: *mut *mut c_void) {
    let f = HOST_GET_DEVICE_QUEUE2.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return;
    }
    // SAFETY: the host's `vkGetDeviceQueue2`, with the engine's arguments.
    let f: extern "C" fn(*mut c_void, *const c_void, *mut *mut c_void) = unsafe { std::mem::transmute(f) };
    f(device, info, queue);
    if !queue.is_null() && !info.is_null() {
        // SAFETY: `queueFamilyIndex` is 20 bytes into `VkDeviceQueueInfo2`,
        // and the driver has just written the handle.
        let family = unsafe { std::ptr::read_unaligned((info as *const u8).add(20) as *const u32) };
        super::frame_capture::queue_obtained(device, family, unsafe { *queue });
    }
}

/// The real `vkAcquireNextImageKHR`. Interposed for one status code: the
/// semaphore, the fence and the image index pass through untouched.
///
/// **`VK_SUBOPTIMAL_KHR` is reported to the engine as `VK_SUCCESS`.** Both are
/// success codes and both hand back a valid, acquired image; suboptimal adds
/// only "the swapchain could be rebuilt to fit the surface better". cordial
/// (upstream) traced a crash on a Wayland fullscreen exit on RADV to the
/// engine's answer to that hint -- a `PRESENT_SRC_KHR` barrier recorded
/// against `VK_NULL_HANDLE` -- and showed that returning `VK_SUCCESS` for the
/// same acquire, with nothing else changed, removed the barrier. That is the
/// evidence this rests on. It has not been reproduced on this host, so that
/// FreeBSD's RADV reaches the same path is `INFERRED`.
///
/// What is given up is the hint, and nothing here relies on it: a size change
/// reaches the engine as a new surface extent from
/// `vkGetPhysicalDeviceSurfaceCapabilitiesKHR`, which is what it rebuilds
/// from. `VK_ERROR_OUT_OF_DATE_KHR` is left alone, because there no
/// image was acquired and calling it success would be a lie the engine then
/// renders into. `vkQueuePresentKHR`'s suboptimal is left alone too; nobody
/// has shown the engine mishandling it there.
///
/// `INTOXICATED_ACQUIRE_SUBOPTIMAL=pass` forwards the driver's status
/// unchanged, which is the control. Every withheld code is counted and printed
/// at powers of ten, so a log shows the substitution happening.
static HOST_ACQUIRE_NEXT_IMAGE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

extern "C" fn vk_acquire_next_image_khr(
    device: *mut c_void,
    swapchain: u64,
    timeout: u64,
    semaphore: u64,
    fence: u64,
    image_index: *mut u32,
) -> i32 {
    let f = HOST_ACQUIRE_NEXT_IMAGE.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    type Fn_ = extern "C" fn(*mut c_void, u64, u64, u64, u64, *mut u32) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    let rc = f(device, swapchain, timeout, semaphore, fence, image_index);
    let reported = acquire_status_for_engine(rc, pass_suboptimal_acquire());
    if reported != rc {
        use std::sync::atomic::{AtomicU64, Ordering};
        static WITHHELD: AtomicU64 = AtomicU64::new(0);
        let n = WITHHELD.fetch_add(1, Ordering::Relaxed) + 1;
        if is_first_or_power_of_ten(n) {
            println!(
                "[android] vulkan: vkAcquireNextImageKHR returned VK_SUBOPTIMAL_KHR, reported to the \
                 engine as VK_SUCCESS ({n} so far; INTOXICATED_ACQUIRE_SUBOPTIMAL=pass forwards it)"
            );
        }
    }
    reported
}

fn pass_suboptimal_acquire() -> bool {
    static PASS: OnceLock<bool> = OnceLock::new();
    *PASS.get_or_init(|| {
        std::env::var("INTOXICATED_ACQUIRE_SUBOPTIMAL").is_ok_and(|v| v.trim().eq_ignore_ascii_case("pass"))
    })
}

/// The status the engine is given for an acquire the driver answered `rc`.
fn acquire_status_for_engine(rc: i32, pass: bool) -> i32 {
    if rc == VK_SUBOPTIMAL_KHR && !pass {
        VK_SUCCESS
    } else {
        rc
    }
}

/// The real `vkQueuePresentKHR`, resolved on first request and then called
/// through unchanged.
static HOST_QUEUE_PRESENT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

extern "C" fn vk_queue_present_khr(queue: *mut c_void, info: *const c_void) -> i32 {
    crate::android::glcount::QUEUE_PRESENT
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // How evenly, not just how often. A count is a mean and a mean hides
    // judder -- see `frame_pacing`.
    crate::android::frame_pacing::record_present();
    let f = HOST_QUEUE_PRESENT.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return 0;
    }
    // SAFETY: resolved from the host loader for exactly this name.
    let f: extern "C" fn(*mut c_void, *const c_void) -> i32 = unsafe { std::mem::transmute(f) };
    // A screenshot, if one was asked for, before the frame goes anywhere.
    //
    // Here rather than after the present because this is the only moment the
    // image is both complete and in a layout the copy can name: the engine has
    // finished rendering it and left it in `VK_IMAGE_LAYOUT_PRESENT_SRC_KHR`.
    // Once the present has been forwarded the image belongs to the driver and
    // reading it is a race. `frame_capture::present` submits the copy and
    // forwards the present itself, with its wait list swapped for the copy's
    // semaphore; on every other frame this is one atomic load.
    let rc = if super::frame_capture::pending() {
        super::frame_capture::present(queue, info, |i| f(queue, i))
    } else {
        f(queue, info)
    };
    if rc != VK_SUCCESS {
        report_present_result(rc);
    }
    rc
}

/// Ask for the next presented frame to be written to `path`, and wait for it.
///
/// Blocking, with a bound, because the caller is a socket handler answering a
/// harness that wants the file to exist by the time it is told `ok`. The bound
/// matters more than the wait: a client whose engine has stopped presenting --
/// which is the exact failure this whole surface was built to investigate --
/// would otherwise hang the harness that came to look at it. See
/// `frame_capture::request` for the bounds and what each thread does.
pub fn request_capture(path: &str) -> Result<String, String> {
    super::frame_capture::request(path)
}

/// The extent of the most recently created swapchain, for callers reporting
/// state; `(0, 0)` before the first.
pub fn last_extent() -> (u32, u32) {
    super::frame_capture::extent()
}

/// Say when a present came back as anything other than `VK_SUCCESS`, at the
/// first one of each code and then at each power of ten.
///
/// Cordial forwards this return value untouched and always has, so it is not
/// swallowed here — but "not swallowed" and "acted on" are different claims and
/// nothing could tell them apart from outside. `VK_SUBOPTIMAL_KHR` and
/// `VK_ERROR_OUT_OF_DATE_KHR` are how the driver says the swapchain no longer
/// matches the surface, which is exactly the shape of the fullscreen bug where
/// the engine keeps painting at its old size in a new-sized slot: an engine
/// that ignores them would look identical to a Cordial that ate them. Now the
/// log says which.
///
/// Counted rather than printed per call for the reason `input::
/// report_unregistered` gives: one line would be indistinguishable from a
/// transient at a resize, and one per frame would bury the run.
fn report_present_result(rc: i32) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SUBOPTIMAL: AtomicU64 = AtomicU64::new(0);
    static OUT_OF_DATE: AtomicU64 = AtomicU64::new(0);
    static OTHER: AtomicU64 = AtomicU64::new(0);
    let (counter, name) = match rc {
        VK_SUBOPTIMAL_KHR => (&SUBOPTIMAL, "VK_SUBOPTIMAL_KHR"),
        VK_ERROR_OUT_OF_DATE_KHR => (&OUT_OF_DATE, "VK_ERROR_OUT_OF_DATE_KHR"),
        _ => (&OTHER, "a non-success code"),
    };
    let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if is_first_or_power_of_ten(n) {
        println!("[android] vulkan: vkQueuePresentKHR returned {name} ({rc}), {n} so far");
    }
}

/// Whether a count is the first or a power of ten, the reporting cadence this
/// file and `input::report_unregistered` share.
///
/// A free function rather than a trait on `u64`: the trait bought nothing and
/// put a method with a name like this on every integer in the module.
fn is_first_or_power_of_ten(n: u64) -> bool {
    let mut p = 1u64;
    while p < n {
        let next = p.saturating_mul(10);
        if next == p {
            return false;
        }
        p = next;
    }
    p == n
}

// ------------------------------------------------------------- present mode
//
// Cordial did not ask for a present mode until this existed, so the engine's
// own choice stood, and the engine chooses `VK_PRESENT_MODE_FIFO_KHR` — the one
// mode the specification guarantees, and a hard vsync lock. What that costs was
// measured rather than assumed: with input driven continuously for the whole
// window, presents come out equal to the output's refresh and stay there, 60.0
// on a 59.88 Hz panel and 49.4 on a 49.96 Hz one, unchanged by fullscreen at
// four times the pixels. Sober, on the same machine and the same APK, reports
// above both, so the ceiling is FIFO and not the engine.
//
// Read AGENTS.md's "Do not use present counts as a frame rate" before repeating
// any of that. Presents fall to exactly 1.0 a second after about thirteen idle
// seconds, so a count taken over a window with no input flowing measures the
// idle throttle and nothing else.

/// The `VkInstance` this shim created, so instance-level commands can be
/// resolved later — [`supported_present_modes`] needs
/// `vkGetPhysicalDeviceSurfacePresentModesKHR`, which cannot be fetched with a
/// null instance.
static HOST_INSTANCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The `VkPhysicalDevice` the engine created its logical device from, recorded
/// by [`vk_create_device`].
///
/// One slot, not a map. The engine creates exactly one logical device, and
/// nothing in this runtime has ever seen it create a second; a map keyed by
/// `VkDevice` would be more code defending against a case that would also need
/// a second window to be worth anything. If a build ever does create two, the
/// consequence is bounded — the present-mode query would be asked of the wrong
/// physical device and would answer for a GPU that is not rendering, which
/// shows up as MAILBOX being offered where it is not supported and
/// `vkCreateSwapchainKHR` failing loudly rather than silently.
static PHYSICAL_DEVICE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

static HOST_CREATE_DEVICE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `vkCreateDevice`, forwarded byte for byte after noting which physical device
/// it was called against. Nothing else about it is touched, and deliberately so:
/// `VkDeviceCreateInfo` carries queue priorities, enabled features and an
/// extension list that this file has no business having an opinion about.
extern "C" fn vk_create_device(
    physical_device: *mut c_void,
    create_info: *const c_void,
    allocator: *const c_void,
    device_out: *mut *mut c_void,
) -> i32 {
    let f = HOST_CREATE_DEVICE.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    PHYSICAL_DEVICE.store(physical_device as usize, std::sync::atomic::Ordering::Relaxed);
    // The first queue family the engine asked for, read out of its own
    // `VkDeviceCreateInfo`: a screenshot's command pool is per family, and
    // this is its guess until a queue lookup or a present says which family
    // presents. Offsets are the specification's C layout:
    // `queueCreateInfoCount` at 20, the array pointer at 24, and
    // `queueFamilyIndex` 20 bytes into the first element.
    let mut first_family = None;
    if !create_info.is_null() {
        // SAFETY: the caller passes a valid `VkDeviceCreateInfo`, and only the
        // two documented fields are read.
        unsafe {
            let base = create_info as *const u8;
            let count = std::ptr::read_unaligned(base.add(20) as *const u32);
            let infos = std::ptr::read_unaligned(base.add(24) as *const *const u8);
            if count > 0 && !infos.is_null() {
                first_family = Some(std::ptr::read_unaligned(infos.add(20) as *const u32));
            }
        }
    }
    type Fn_ = extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut *mut c_void) -> i32;
    // SAFETY: resolved from the host loader for exactly this name, and called
    // with the caller's own arguments unchanged.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    announce_physical_device(physical_device);
    // The one change made to the create info, and only on a GPU whose ETC2 is
    // emulated: the feature the engine was told exists is withheld from the
    // driver that lacks it. Dropped straight after the call, which puts back
    // anything it cleared in the engine's own structures.
    let stripped = super::vulkan_etc::strip_device_features(physical_device, create_info);
    let info = stripped.as_ref().map_or(create_info, |s| s.as_ptr());
    let rc = f(physical_device, info, allocator, device_out);
    drop(stripped);
    if rc == VK_SUCCESS && !device_out.is_null() {
        // SAFETY: success means the driver wrote the handle.
        let device = unsafe { *device_out };
        super::vulkan_etc::device_created(physical_device, device);
        super::frame_capture::device_created(physical_device, device, first_family);
    }
    rc
}

/// What a physical device says it is, read once per handle.
#[derive(Clone)]
struct DeviceIdentity {
    name: String,
    vendor_id: u32,
    device_id: u32,
    driver_version: u32,
    api_version: u32,
}

const VENDOR_NVIDIA: u32 = 0x10DE;

fn device_identity(physical_device: *mut c_void) -> Option<DeviceIdentity> {
    static KNOWN: std::sync::Mutex<Vec<(usize, DeviceIdentity)>> = std::sync::Mutex::new(Vec::new());
    if physical_device.is_null() {
        return None;
    }
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, id)) = known.iter().find(|(pd, _)| *pd == physical_device as usize) {
        return Some(id.clone());
    }
    let f = host_instance_proc(c"vkGetPhysicalDeviceProperties");
    if f.is_null() {
        return None;
    }
    type Fn_ = extern "C" fn(*mut c_void, *mut u8);
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    // `VkPhysicalDeviceProperties` is 824 bytes on LP64. The buffer is larger
    // so a driver can never write past it, and `u64` so `limits` is aligned.
    let mut buffer = [0u64; 128];
    f(physical_device, buffer.as_mut_ptr() as *mut u8);
    // SAFETY: the buffer is 1024 initialised bytes.
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr() as *const u8, 1024) };
    // apiVersion 0, driverVersion 4, vendorID 8, deviceID 12, deviceType 16,
    // deviceName 20..276.
    let word = |at: usize| u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let name = &bytes[20..276];
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    let id = DeviceIdentity {
        name: String::from_utf8_lossy(&name[..end]).into_owned(),
        api_version: word(0),
        driver_version: word(4),
        vendor_id: word(8),
        device_id: word(12),
    };
    known.push((physical_device as usize, id.clone()));
    Some(id)
}

/// The device's own name, or its handle when it cannot be asked, for log
/// lines elsewhere in this directory.
pub(super) fn device_name(physical_device: *mut c_void) -> String {
    device_identity(physical_device).map_or_else(|| format!("{physical_device:p}"), |id| id.name)
}

/// `driverVersion` as text. It is vendor-defined: Mesa packs it like an API
/// version, NVIDIA as 10.8.8.6 bits -- 575.64.5 reads as nonsense the other
/// way, which is the mistake this exists to not make in a bug report.
fn driver_version_text(vendor_id: u32, v: u32) -> String {
    if vendor_id == VENDOR_NVIDIA {
        format!("{}.{}.{:02}", v >> 22, (v >> 14) & 0xff, (v >> 6) & 0xff)
    } else {
        format!("{}.{}.{}", (v >> 22) & 0x7f, (v >> 12) & 0x3ff, v & 0xfff)
    }
}

/// Say which GPU the engine built its device on, once per device, for every
/// vendor.
///
/// Which GPU a session ran on is the first thing a graphics report needs, and
/// on a machine with two it is not the one anybody assumes. From
/// `vkCreateDevice`, so it names the device actually used rather than one the
/// engine merely enumerated. The idea is cordial's (upstream); the line is
/// this project's own.
fn announce_physical_device(physical_device: *mut c_void) {
    let Some(id) = device_identity(physical_device) else { return };
    println!(
        "[android] vulkan: rendering on \"{}\" (vendor 0x{:04x}, device 0x{:04x}, driver {}, Vulkan {})",
        id.name,
        id.vendor_id,
        id.device_id,
        driver_version_text(id.vendor_id, id.driver_version),
        driver_version_text(0, id.api_version),
    );
}

static HOST_GET_PRESENT_MODES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Status codes worth asking again for: `VK_ERROR_UNKNOWN`,
/// `VK_ERROR_INITIALIZATION_FAILED` and `VK_ERROR_SURFACE_LOST_KHR`, the three
/// reported for this call failing on NVIDIA laptops. Out-of-memory and device
/// loss are not, because a second ask cannot change either.
fn present_modes_failure_is_retryable(rc: i32) -> bool {
    matches!(rc, -13 | -3 | -1_000_000_000)
}

/// Pauses before each further attempt, in milliseconds: under two seconds in
/// all, spent only on a path that was about to end the session anyway.
const PRESENT_MODES_RETRY_MS: [u64; 4] = [100, 250, 500, 1000];

/// Call `ask` until it stops failing retryably or the pauses run out. The
/// result and how many calls were made. Generic over `pause` so a test can
/// watch the schedule without waiting through it.
fn ask_with_retries(mut ask: impl FnMut() -> i32, mut pause: impl FnMut(u64)) -> (i32, u32) {
    let mut rc = ask();
    let mut calls = 1;
    for ms in PRESENT_MODES_RETRY_MS {
        if !present_modes_failure_is_retryable(rc) {
            break;
        }
        pause(ms);
        rc = ask();
        calls += 1;
    }
    (rc, calls)
}

/// `INTOXICATED_TEST_FAIL_PRESENT_MODES=N`: fail the first N calls ourselves
/// with `VK_ERROR_UNKNOWN`, and retry them on any vendor, so the schedule can
/// be watched on a driver that never fails. It shows the retry works; it says
/// nothing about whether retrying cures the real failure.
fn injected_present_mode_failures() -> &'static std::sync::atomic::AtomicU32 {
    static LEFT: OnceLock<std::sync::atomic::AtomicU32> = OnceLock::new();
    LEFT.get_or_init(|| {
        let n = std::env::var("INTOXICATED_TEST_FAIL_PRESENT_MODES")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        std::sync::atomic::AtomicU32::new(n)
    })
}

/// `vkGetPhysicalDeviceSurfacePresentModesKHR`, asked again on NVIDIA when it
/// fails, and forwarded untouched on every other vendor.
///
/// The report this answers is upstream's, gathered from Sober's tracker: on
/// hybrid NVIDIA laptops the first present-modes query of a boot fails with
/// `VK_ERROR_UNKNOWN`, the engine treats it as fatal, and reporters got past
/// it by running anything on the GPU once first. **That a pause and a second
/// ask stands in for "running something first" is `INFERRED`** -- the
/// mechanism was never named, and none of it has run on NVIDIA under FreeBSD.
/// The cost of being wrong is under two seconds on a call that was going to
/// end the session regardless; a call that succeeds is never retried.
extern "C" fn vk_get_physical_device_surface_present_modes_khr(
    physical_device: *mut c_void,
    surface: u64,
    count: *mut u32,
    modes: *mut i32,
) -> i32 {
    let f = HOST_GET_PRESENT_MODES.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    type Fn_ = extern "C" fn(*mut c_void, u64, *mut u32, *mut i32) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    let injected = injected_present_mode_failures();
    let nvidia = device_identity(physical_device).is_some_and(|id| id.vendor_id == VENDOR_NVIDIA);
    if !nvidia && injected.load(std::sync::atomic::Ordering::Relaxed) == 0 {
        return f(physical_device, surface, count, modes);
    }
    let (rc, calls) = ask_with_retries(
        || {
            let take = injected.fetch_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |n| n.checked_sub(1),
            );
            if take.is_ok() {
                -13
            } else {
                f(physical_device, surface, count, modes)
            }
        },
        |ms| std::thread::sleep(std::time::Duration::from_millis(ms)),
    );
    if calls > 1 {
        println!(
            "[android] vulkan: vkGetPhysicalDeviceSurfacePresentModesKHR took {calls} calls and returned {rc}{}",
            if present_modes_failure_is_retryable(rc) { "; giving up, the engine will see the failure" } else { "" }
        );
    }
    rc
}

/// What the present-mode setting asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresentModeChoice {
    /// Forward whatever the engine put in `VkSwapchainCreateInfoKHR`. This is
    /// the control for a measurement: `CORDIAL_PRESENT_MODE=off` reproduces the
    /// behaviour of every build before this code existed, in the same session,
    /// which is what AGENTS.md asks a timing claim to come with.
    Untouched,
    /// The first of these the driver advertises for this surface wins;
    /// if it advertises none of them, the engine's own choice stands.
    Prefer(&'static [i32]),
}

/// The flag-layer key that asks for a present mode, and the environment
/// variable that overrides it.
///
/// A `Cordial`-prefixed key rides `flags.rs`'s layering for its precedence and
/// provenance, and `client_settings.rs`'s `is_roblox_flag` filters it back out
/// before anything reaches Roblox's settings document — the engine has no idea
/// this key exists. Exactly the arrangement `graphics.rs`'s
/// `CordialGraphicsBackend` already uses, deliberately, rather than a second
/// way of doing the same thing.
///
/// **This is what makes "unlock the frame rate" available to a plugin without
/// giving a plugin the swapchain.** A plugin writes a value into its own flags
/// layer with `flags.set`; Cordial reads it here and decides what to hand
/// `vkCreateSwapchainKHR`. The plugin never learns that a swapchain exists,
/// cannot name a mode the driver does not advertise, and cannot reach any other
/// Vulkan call — the effect, never the channel (ADR-007). It also inherits the
/// layering's own answer to "who wins": the user's `flags.json` beats every
/// plugin's, so a plugin cannot quietly overrule a mode somebody chose.
pub const PRESENT_MODE_KEY: &str = "CordialPresentMode";

/// `CORDIAL_PRESENT_MODE=off|auto|mailbox|immediate|fifo|fifo-relaxed`.
pub const PRESENT_MODE_ENV: &str = "CORDIAL_PRESENT_MODE";

/// One spelling of a present mode, or `None` if it is not one.
///
/// `None` rather than a fallback, so [`resolve_present_mode`] can say which
/// setting was unreadable. `graphics.rs` makes the same split for the same
/// reason: a switch that looks set and silently does nothing is the failure
/// this project keeps finding.
fn parse_present_mode(text: &str) -> Option<PresentModeChoice> {
    match text.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR])),
        "off" | "engine" => Some(PresentModeChoice::Untouched),
        "mailbox" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR])),
        "immediate" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_IMMEDIATE_KHR])),
        // "As fast as the driver will let me, tearing if that is what it
        // takes." MAILBOX first because it uncaps without tearing where the
        // driver has it; IMMEDIATE is the fallback that always exists. One
        // name for the intent, so a plugin asking for an uncapped frame rate
        // does not have to know which modes this surface advertises.
        "uncapped" => Some(PresentModeChoice::Prefer(&[
            VK_PRESENT_MODE_MAILBOX_KHR,
            VK_PRESENT_MODE_IMMEDIATE_KHR,
        ])),
        "fifo" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_FIFO_KHR])),
        "fifo-relaxed" | "fifo_relaxed" => {
            Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_FIFO_RELAXED_KHR]))
        }
        _ => None,
    }
}

/// The spellings a setting may use, for an error message that lists them.
const PRESENT_MODE_NAMES: &str = "off, auto, mailbox, immediate, uncapped, fifo, fifo-relaxed";

/// Which present mode is in force, and who asked for it.
///
/// Environment first, then the flag layers, then `auto` — the order
/// `graphics.rs::resolve` uses, and for its reason: the environment variable is
/// what a measurement run and the shell both set, so it has to be able to
/// overrule a plugin that was installed to do something else.
///
/// Pure, so the precedence can be tested without a machine that has a Vulkan
/// driver on it.
fn resolve_present_mode(
    from_env: Option<String>,
    from_flags: Option<(String, String)>,
) -> (PresentModeChoice, String) {
    let auto = PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR]);

    if let Some(text) = from_env.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        match parse_present_mode(text) {
            // An explicit `auto` from the environment still lets a plugin have
            // its say, the same way `graphics.rs` treats `automatic`: the user
            // said "you decide", not "ignore everything".
            Some(choice) if choice == auto && text.eq_ignore_ascii_case("auto") => {}
            Some(choice) => return (choice, format!("{PRESENT_MODE_ENV}={text}")),
            None => {
                println!(
                    "[android] vulkan: {PRESENT_MODE_ENV}={text:?} is not a present mode; \
                     using auto. Known: {PRESENT_MODE_NAMES}"
                );
                return (auto, format!("auto, after an unusable {PRESENT_MODE_ENV}"));
            }
        }
    }

    if let Some((source, text)) = from_flags {
        match parse_present_mode(&text) {
            Some(choice) => return (choice, format!("{PRESENT_MODE_KEY}={text} from {source}")),
            None => {
                println!(
                    "[android] vulkan: {PRESENT_MODE_KEY}={text:?} from {source} is not a \
                     present mode; using auto. Known: {PRESENT_MODE_NAMES}"
                );
                return (auto, format!("auto, after an unusable {PRESENT_MODE_KEY}"));
            }
        }
    }

    (auto, "auto".to_string())
}

/// What the flag layers say about [`PRESENT_MODE_KEY`], if anything.
fn present_mode_from_flags() -> Option<(String, String)> {
    let resolved = crate::flag_layers::resolve(crate::flag_layers::collect());
    let entry = resolved.get(PRESENT_MODE_KEY)?;
    Some((entry.source.describe(), entry.value.clone()))
}

/// The present mode this process will ask for, decided once.
///
/// **`auto` is MAILBOX. It was briefly FIFO, and that was measured wrong.**
///
/// The case for FIFO is real and still stands on its own terms: MAILBOX draws
/// every frame the GPU can produce and throws away the ones the display never
/// scans out, so on a 60 Hz panel a scene the GPU could render at 300 fps burns
/// several times the power to show the same sixty frames. On a handheld that is
/// battery and on a laptop it is the fan. FIFO is also the only mode the
/// specification guarantees.
///
/// What that argument left out is latency, and a user found it within the hour:
/// "the mouse feels floaty and weird in roblox", then, with the control run,
/// "switching back to Mailbox fixes the floaty fealing". FIFO queues presents
/// against the display clock, so the cursor and the camera lag the hand by up
/// to the queue depth. MAILBOX has no queue to wait behind -- it replaces the
/// pending image -- which is the whole of the difference in feel.
///
/// **The power argument was reasoned and the latency one was measured**, which
/// is the order this project settles disagreements in. Power is still real, and
/// `fifo` is one row away in Settings, named as the setting that matches the
/// display; the difference is that nobody now pays for it without choosing it.
///
/// Decided once and not re-read: the mode is a field of
/// `VkSwapchainCreateInfoKHR`, so changing it means a new swapchain, and the
/// engine owns when that happens. A setting that appeared to change live and
/// only took effect at the next resize would be worse than one that plainly
/// takes effect at the next launch.
fn present_mode_choice() -> PresentModeChoice {
    static CHOICE: OnceLock<PresentModeChoice> = OnceLock::new();
    *CHOICE.get_or_init(|| {
        let (choice, source) =
            resolve_present_mode(std::env::var(PRESENT_MODE_ENV).ok(), present_mode_from_flags());
        println!("[android] vulkan: present mode setting is {source}");
        choice
    })
}

/// What the driver says it can do with this surface, or `None` if the question
/// could not be asked.
///
/// `None` is not "nothing is supported" — it means the query failed, and the
/// caller leaves the engine's own present mode alone rather than substituting
/// one on a guess. A shim that offered MAILBOX because it could not find out
/// whether MAILBOX exists would be the stub-that-lies AGENTS.md rules out, one
/// layer up.
fn supported_present_modes(surface: u64) -> Option<Vec<i32>> {
    let h = host()?;
    let instance = HOST_INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    let physical_device = PHYSICAL_DEVICE.load(std::sync::atomic::Ordering::Relaxed);
    if instance == 0 || physical_device == 0 {
        return None;
    }
    // SAFETY: `instance` is the real host `VkInstance` this shim created, and
    // the name is the WSI extension's own documented export.
    let f = unsafe {
        (h.get_instance_proc_addr)(
            instance as *mut c_void,
            c"vkGetPhysicalDeviceSurfacePresentModesKHR".as_ptr(),
        )
    };
    if f.is_null() {
        return None;
    }
    type Fn_ = extern "C" fn(*mut c_void, u64, *mut u32, *mut i32) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };

    // The two-call idiom, the same one
    // `vk_enumerate_instance_extension_properties` runs against the host above.
    let mut count: u32 = 0;
    if f(physical_device as *mut c_void, surface, &mut count, std::ptr::null_mut()) != VK_SUCCESS {
        return None;
    }
    let mut modes = vec![0i32; count as usize];
    if count > 0
        && f(physical_device as *mut c_void, surface, &mut count, modes.as_mut_ptr()) != VK_SUCCESS
    {
        return None;
    }
    modes.truncate(count as usize);
    Some(modes)
}

/// What the driver will let this surface hold, as `(minImageCount,
/// maxImageCount)`, with `0` for max meaning "no limit" exactly as the
/// specification defines it.
///
/// `None` on the same terms as [`supported_present_modes`]: the question could
/// not be asked, so the caller changes nothing rather than guessing.
fn surface_image_count_limits(surface: u64) -> Option<(u32, u32)> {
    surface_capabilities(surface).map(|caps| (caps.min_image_count, caps.max_image_count))
}

/// The surface's capabilities, or `None` when they could not be asked for.
fn surface_capabilities(surface: u64) -> Option<VkSurfaceCapabilitiesKHR> {
    let h = host()?;
    let instance = HOST_INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    let physical_device = PHYSICAL_DEVICE.load(std::sync::atomic::Ordering::Relaxed);
    if instance == 0 || physical_device == 0 {
        return None;
    }
    // SAFETY: `instance` is the real host `VkInstance` this shim created, and
    // the name is the WSI extension's own documented export.
    let f = unsafe {
        (h.get_instance_proc_addr)(
            instance as *mut c_void,
            c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR".as_ptr(),
        )
    };
    if f.is_null() {
        return None;
    }
    type Fn_ = extern "C" fn(*mut c_void, u64, *mut VkSurfaceCapabilitiesKHR) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    let mut caps = VkSurfaceCapabilitiesKHR {
        min_image_count: 0,
        max_image_count: 0,
        current_extent: VkExtent2D { width: 0, height: 0 },
        min_image_extent: VkExtent2D { width: 0, height: 0 },
        max_image_extent: VkExtent2D { width: 0, height: 0 },
        max_image_array_layers: 0,
        supported_transforms: 0,
        current_transform: 0,
        supported_composite_alpha: 0,
        supported_usage_flags: 0,
    };
    if f(physical_device as *mut c_void, surface, &mut caps) != VK_SUCCESS {
        return None;
    }
    Some(caps)
}

static HOST_CREATE_SWAPCHAIN: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// `vkCreateSwapchainKHR`, with `presentMode` substituted when the driver has
/// something better than what the engine asked for.
///
/// **This overrides a choice the engine made explicitly, which is a decision
/// and not a translation.** Everything else in this file substitutes one
/// spelling of the same thing for another (an Android surface for an Xlib
/// one, an extension name for the name the same capability has on desktop). This
/// does not: FIFO is a mode the engine named, the driver implements, and would
/// otherwise get. The argument for doing it anyway is that FIFO is also the
/// mode a client picks when it cannot find out what else exists, which is the
/// position Roblox's Android renderer is in — Android has had MAILBOX since
/// Vulkan shipped, but a phone's power budget makes vsync-locked the right
/// default there and a desktop's does not. The engine has no setting for this
/// and no way to learn it is on a desktop, so the choice has to be made
/// somewhere or not at all.
///
/// Reversible without recompiling, and the reversal is a supported
/// configuration rather than a debugging leftover: `CORDIAL_PRESENT_MODE=off`
/// forwards the engine's own choice untouched. The chosen mode is printed
/// unconditionally because "what did Cordial substitute" is exactly what a bug
/// report about tearing or stutter needs, and a trace flag would hide it.
///
/// FIFO stays the fallback on every path through here, because FIFO is the only
/// present mode the specification requires an implementation to support. A
/// client that assumes MAILBOX exists works on Mesa and breaks on some drivers.
/// Records what a capture needs, then creates the swapchain as before.
///
/// A wrapper rather than an edit to each of the inner function's several early
/// returns, so that "what was created" is recorded in exactly one place no
/// matter which path produced it. The alternative reliably grows a route that
/// forgets, and a capture against a stale swapchain handle is a driver crash
/// rather than a wrong picture.
extern "C" fn vk_create_swapchain_khr(
    device: *mut c_void,
    create_info: *const VkSwapchainCreateInfoKHR,
    allocator: *const c_void,
    swapchain_out: *mut u64,
) -> i32 {
    // Diagnostic: log the engine function that creates the swapchain (the render
    // thread's render path), so it can be decompiled. Reads the saved return
    // address at [rbp+8]; subtract the run's libroblox base for the VA.
    if std::env::var_os("INTOXICATED_LOG_SWC_CALLER").is_some() {
        let ra: usize;
        // SAFETY: reading the caller's return address from the standard frame.
        unsafe { std::arch::asm!("mov {}, [rbp+8]", out(reg) ra, options(nostack, preserves_flags)); }
        eprintln!("[swc-caller] vkCreateSwapchainKHR called from return-address {ra:#x}");
    }
    // A devctl screenshot copies out of the swapchain image, and
    // `vkCmdCopyImageToBuffer` needs `VK_IMAGE_USAGE_TRANSFER_SRC_BIT` on it.
    // Whether the engine asks for it is not known, so it is added, but only
    // when dev control is on (the only way to ask for a screenshot) and the
    // surface supports it. Every other field is the engine's.
    let widened = with_transfer_src(create_info);
    let create_info = widened.as_ref().map_or(create_info, |w| w as *const VkSwapchainCreateInfoKHR);
    let rc = vk_create_swapchain_inner(device, create_info, allocator, swapchain_out);
    if rc == VK_SUCCESS && !create_info.is_null() && !swapchain_out.is_null() {
        // SAFETY: both pointers are the caller's (or our copy of the caller's
        // struct), checked for null, and the driver has just reported success
        // so `swapchain_out` is written.
        unsafe {
            let info = &*create_info;
            super::frame_capture::swapchain_created(
                device,
                *swapchain_out,
                info.image_extent.width,
                info.image_extent.height,
                info.image_format,
            );
        }
    }
    rc
}

/// `VK_IMAGE_USAGE_TRANSFER_SRC_BIT`.
const IMAGE_USAGE_TRANSFER_SRC: u32 = 0x1;

/// The engine's swapchain create info with `TRANSFER_SRC` added to its image
/// usage, or `None` to pass the engine's own through. See the caller.
fn with_transfer_src(create_info: *const VkSwapchainCreateInfoKHR) -> Option<VkSwapchainCreateInfoKHR> {
    // SAFETY: the caller's own struct; a null one is forwarded untouched.
    let info = unsafe { create_info.as_ref() }?;
    if info.image_usage & IMAGE_USAGE_TRANSFER_SRC != 0 || !crate::devctl::enabled() {
        return None;
    }
    match surface_capabilities(info.surface) {
        Some(caps) if caps.supported_usage_flags & IMAGE_USAGE_TRANSFER_SRC != 0 => {
            println!(
                "[android] vulkan: swapchain imageUsage 0x{:x} -> 0x{:x} (TRANSFER_SRC, for devctl screenshot)",
                info.image_usage,
                info.image_usage | IMAGE_USAGE_TRANSFER_SRC
            );
            Some(VkSwapchainCreateInfoKHR { image_usage: info.image_usage | IMAGE_USAGE_TRANSFER_SRC, ..*info })
        }
        Some(_) => {
            println!(
                "[android] vulkan: swapchain imageUsage 0x{:x}; the surface does not offer TRANSFER_SRC, so a \
                 devctl screenshot copies from an image not created for it",
                info.image_usage
            );
            None
        }
        None => None,
    }
}

extern "C" fn vk_create_swapchain_inner(
    device: *mut c_void,
    create_info: *const VkSwapchainCreateInfoKHR,
    allocator: *const c_void,
    swapchain_out: *mut u64,
) -> i32 {
    let f = HOST_CREATE_SWAPCHAIN.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    type Fn_ =
        extern "C" fn(*mut c_void, *const VkSwapchainCreateInfoKHR, *const c_void, *mut u64) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };

    // SAFETY: `create_info` is the caller's own `VkSwapchainCreateInfoKHR`; a
    // null one is the caller's bug, forwarded so the host reports it on its own
    // terms rather than being masked here.
    let Some(info) = (unsafe { create_info.as_ref() }) else {
        return f(device, create_info, allocator, swapchain_out);
    };
    // The extent, unconditionally and on the same argument the present mode is
    // printed on: when the client is letterboxed on one side and clipped on the
    // other, the first thing worth knowing is what size the swapchain it is
    // painting into was built at, and whether it was ever built again. It is one
    // line per swapchain, not per frame.
    println!(
        "[android] vulkan: vkCreateSwapchainKHR extent {}x{}, minImageCount {} (old swapchain {})",
        info.image_extent.width,
        info.image_extent.height,
        info.min_image_count,
        if info.old_swapchain == 0 { "none" } else { "recreated" },
    );
    let asked = info.present_mode;

    let PresentModeChoice::Prefer(preferences) = present_mode_choice() else {
        println!(
            "[android] vulkan: swapchain present mode {} (the engine's own choice; \
             CORDIAL_PRESENT_MODE=off)",
            present_mode_name(asked)
        );
        return f(device, create_info, allocator, swapchain_out);
    };

    let Some(supported) = supported_present_modes(info.surface) else {
        println!(
            "[android] vulkan: swapchain present mode {} (could not ask the driver what it \
             supports, so the engine's own choice stands)",
            present_mode_name(asked)
        );
        return f(device, create_info, allocator, swapchain_out);
    };
    let advertised: Vec<&str> = supported.iter().map(|&m| present_mode_name(m)).collect();

    let chosen = preferences.iter().copied().find(|m| supported.contains(m)).unwrap_or(asked);
    if chosen == asked {
        println!(
            "[android] vulkan: swapchain present mode {} (unchanged; driver offers {})",
            present_mode_name(asked),
            advertised.join(", ")
        );
        return f(device, create_info, allocator, swapchain_out);
    }

    println!(
        "[android] vulkan: swapchain present mode {} -> {} (driver offers {})",
        present_mode_name(asked),
        present_mode_name(chosen),
        advertised.join(", ")
    );
    // Substituting the mode alone leaves the swapchain sized for the mode the
    // engine asked for, and that is not the same swapchain. FIFO is a queue:
    // two images is enough, because the presentation engine hands one back
    // every refresh. MAILBOX and IMMEDIATE are not queues -- the pending image
    // is *replaced*, so with two images the only spare is the one on screen and
    // the renderer stalls in `vkAcquireNextImageKHR` waiting for a refresh it
    // was substituted in specifically to stop waiting for. Three is the count
    // that makes the substitution mean anything.
    //
    // Raised, never lowered, and clamped to what the driver will hold:
    // `maxImageCount == 0` is the specification's own "no limit" and not a
    // limit of zero.
    //
    // Measured rather than assumed, and the answer is that this has never
    // fired. On 2026-08-20 the engine asked for `minImageCount 3` on every
    // swapchain; **on 2026-08-25, on the same build of Cordial and a current
    // APK, every swapchain in the log asks for 4** -- first creation and
    // recreation alike. The engine's request is not a constant and the older
    // note read as though it were. The conclusion survives the correction,
    // because both numbers are already at least three, so the raise below stays
    // untaken; but nobody should quote "the engine asks for three" as a fact
    // about this engine. Kept because the substitution is what makes three a
    // *requirement* rather than the engine's preference, and a build that asked
    // for two would otherwise stall silently.
    let mut images = info.min_image_count;
    if !matches!(chosen, VK_PRESENT_MODE_FIFO_KHR | VK_PRESENT_MODE_FIFO_RELAXED_KHR)
        && images < 3
    {
        match surface_image_count_limits(info.surface) {
            Some((_, max)) if max != 0 && max < 3 => println!(
                "[android] vulkan: minImageCount stays {images}; {} wants three and the driver \
                 caps this surface at {max}",
                present_mode_name(chosen),
            ),
            Some(_) => {
                println!(
                    "[android] vulkan: minImageCount {images} -> 3 (a replacement mode needs a \
                     spare image; two would stall the renderer on the refresh {} exists to skip)",
                    present_mode_name(chosen),
                );
                images = 3;
            }
            None => println!(
                "[android] vulkan: minImageCount stays {images}; could not ask the driver how \
                 many images this surface allows"
            ),
        }
    }
    let patched =
        VkSwapchainCreateInfoKHR { present_mode: chosen, min_image_count: images, ..*info };
    // SAFETY: `patched` differs from the caller's struct in two scalar fields
    // and matches the host's layout exactly (see the module doc on Vulkan's ABI
    // being the same struct on Android and desktop Linux); every pointer inside
    // it is the caller's own and outlives this call.
    f(device, &patched, allocator, swapchain_out)
}

extern "C" fn vk_create_instance(
    create_info: *const VkInstanceCreateInfo,
    allocator: *const c_void,
    instance_out: *mut *mut c_void,
) -> i32 {
    let Some(h) = host() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let Some(info) = (unsafe { create_info.as_ref() }) else {
        // SAFETY: `create_info` is caller-supplied; a null pointer here is the
        // caller's bug, not this shim's — hand it to the host unchanged and let
        // it report `VK_ERROR_INITIALIZATION_FAILED` on its own terms.
        return unsafe { (h.create_instance)(create_info, allocator, instance_out) };
    };

    let count = info.enabled_extension_count as usize;
    // SAFETY: `count` and `pp_enabled_extension_names` are the caller's own
    // paired length and pointer, per the Vulkan struct contract.
    let names: &[*const c_char] = if count == 0 || info.pp_enabled_extension_names.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(info.pp_enabled_extension_names, count) }
    };

    // The host must never be asked to enable an extension it does not
    // implement. `VK_KHR_android_surface` only exists in what Roblox sees —
    // `vk_enumerate_instance_extension_properties` invented it — so it is
    // rewritten back to the real extension for whichever backend is live
    // before this ever reaches Mesa. Everything else passes through
    // untouched, including extensions this shim knows nothing about; the
    // host rejecting one it truly lacks is the correct failure, not
    // something to mask here.
    let real_name = real_surface_extension_name();
    let mut swapped = false;
    let rewritten: Vec<*const c_char> = names
        .iter()
        .map(|&p| {
            if !p.is_null() && unsafe { CStr::from_ptr(p) }.to_bytes() == b"VK_KHR_android_surface"
            {
                swapped = true;
                real_name.as_ptr()
            } else {
                p
            }
        })
        .collect();

    crate::android::trace(format_args!(
        "vkCreateInstance: {count} extension(s) requested, VK_KHR_android_surface -> {}: {swapped}",
        real_name.to_string_lossy()
    ));

    let patched = VkInstanceCreateInfo {
        pp_enabled_extension_names: if rewritten.is_empty() {
            info.pp_enabled_extension_names
        } else {
            rewritten.as_ptr()
        },
        ..*info
    };
    // SAFETY: `patched` matches the host's `VkInstanceCreateInfo` layout exactly
    // (see the module doc); `rewritten` outlives this call.
    let rc = unsafe { (h.create_instance)(&patched, allocator, instance_out) };

    // Kept because instance-level commands cannot be reached without it:
    // `vkGetInstanceProcAddr(NULL, ...)` only answers for the three global
    // commands, and `supported_present_modes` needs one that is not among them.
    if rc == VK_SUCCESS {
        // SAFETY: `vkCreateInstance` returning `VK_SUCCESS` is its own contract
        // that it wrote a valid handle through `instance_out`.
        if let Some(&instance) = unsafe { instance_out.as_ref() } {
            HOST_INSTANCE.store(instance as usize, std::sync::atomic::Ordering::Relaxed);
        }
    }
    rc
}

extern "C" fn vk_enumerate_instance_extension_properties(
    layer_name: *const c_char,
    property_count: *mut u32,
    properties: *mut VkExtensionProperties,
) -> i32 {
    let Some(h) = host() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    if property_count.is_null() {
        return VK_ERROR_INITIALIZATION_FAILED;
    }

    // The two-call idiom, run once against the host to build the real list.
    let mut host_count: u32 = 0;
    // SAFETY: `layer_name` is the caller's own pointer, forwarded unchanged;
    // `host_count` is a valid local out-parameter.
    let rc = unsafe {
        (h.enumerate_instance_extension_properties)(layer_name, &mut host_count, std::ptr::null_mut())
    };
    if rc != VK_SUCCESS {
        return rc;
    }
    let mut combined = vec![VkExtensionProperties::zeroed(); host_count as usize];
    if host_count > 0 {
        // SAFETY: `combined` has exactly `host_count` elements, matching the
        // count this same call just reported.
        let rc = unsafe {
            (h.enumerate_instance_extension_properties)(
                layer_name,
                &mut host_count,
                combined.as_mut_ptr(),
            )
        };
        if rc != VK_SUCCESS {
            return rc;
        }
        combined.truncate(host_count as usize);
    }

    // Mesa reports its own name for this capability, `VK_KHR_xlib_surface`
    // (see `real_surface_extension_name`). Roblox will only ever ask a
    // Vulkan loader for `VK_KHR_android_surface`, because that is the only
    // surface extension Android ever had. Advertise it whenever the host has
    // the capability it stands in for — layer-provided extension lists
    // (`layer_name` non-null) are left as the layer reported them, since this
    // is an ICD-level substitution, not a layer's.
    let real_name = real_surface_extension_name();
    let has_real = combined.iter().any(|p| p.name_matches(real_name.to_bytes()));
    let has_android = combined
        .iter()
        .any(|p| p.name_matches(b"VK_KHR_android_surface"));
    if layer_name.is_null() && has_real && !has_android {
        combined.push(VkExtensionProperties::named(
            "VK_KHR_android_surface",
            ANDROID_SURFACE_SPEC_VERSION,
        ));
        crate::android::trace(format_args!(
            "vkEnumerateInstanceExtensionProperties: advertising VK_KHR_android_surface (backing {})",
            real_name.to_string_lossy()
        ));
    }

    let combined_count = combined.len() as u32;
    if properties.is_null() {
        // SAFETY: caller-supplied out-parameter, per the Vulkan two-call idiom.
        unsafe { *property_count = combined_count };
        return VK_SUCCESS;
    }

    // SAFETY: the caller sets `*property_count` to the capacity of `properties`
    // before this call, per the Vulkan two-call idiom.
    let requested = unsafe { *property_count };
    let to_copy = requested.min(combined_count);
    // SAFETY: `properties` has room for at least `requested` entries per the
    // caller's own contract; `to_copy` is bounded by both that and `combined`'s
    // real length.
    unsafe {
        std::ptr::copy_nonoverlapping(combined.as_ptr(), properties, to_copy as usize);
        *property_count = to_copy;
    }
    if to_copy < combined_count {
        VK_INCOMPLETE
    } else {
        VK_SUCCESS
    }
}

/// `vkCreateAndroidSurfaceKHR`, answered with `vkCreateXlibSurfaceKHR`.
///
/// The `ANativeWindow*` inside `pCreateInfo` is Cordial's own (there is
/// exactly one window), so it is not read; the real handles come from the
/// window singleton, the same pair `egl_create_window_surface` already
/// substitutes for EGL in `window.rs`.
extern "C" fn vk_create_android_surface_khr(
    instance: *mut c_void,
    create_info: *const VkAndroidSurfaceCreateInfoKHR,
    allocator: *const c_void,
    surface_out: *mut *mut c_void,
) -> i32 {
    let _ = create_info;
    let Some(h) = host() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };

    let Some(win) = crate::android::window::current() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    // SAFETY: `instance` is a real host `VkInstance` by the time the engine
    // can reach this call, and the name is Mesa's own documented export.
    let f =
        unsafe { (h.get_instance_proc_addr)(instance, c"vkCreateXlibSurfaceKHR".as_ptr()) };
    if f.is_null() {
        return VK_ERROR_EXTENSION_NOT_PRESENT;
    }
    type Fn_ = unsafe extern "C" fn(
        *mut c_void,
        *const VkXlibSurfaceCreateInfoKHR,
        *const c_void,
        *mut *mut c_void,
    ) -> i32;
    // SAFETY: resolved from the host for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    let xlib_info = VkXlibSurfaceCreateInfoKHR {
        s_type: VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR,
        p_next: std::ptr::null(),
        flags: 0,
        dpy: win.egl_native_display(),
        window: win.egl_native_window(),
    };
    crate::android::trace(format_args!("vkCreateAndroidSurfaceKHR -> vkCreateXlibSurfaceKHR"));
    // SAFETY: `xlib_info` matches Mesa's `VkXlibSurfaceCreateInfoKHR`
    // layout exactly (see the module doc); `instance`, `allocator`
    // and `surface_out` are the caller's own arguments, forwarded
    // unchanged.
    unsafe { f(instance, &xlib_info, allocator, surface_out) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_suboptimal_acquire_is_reported_as_success() {
        assert_eq!(acquire_status_for_engine(VK_SUBOPTIMAL_KHR, false), VK_SUCCESS);
        assert_eq!(acquire_status_for_engine(VK_SUBOPTIMAL_KHR, true), VK_SUBOPTIMAL_KHR, "the control");
        assert_eq!(acquire_status_for_engine(VK_SUCCESS, false), VK_SUCCESS);
        assert_eq!(acquire_status_for_engine(VK_ERROR_OUT_OF_DATE_KHR, false), VK_ERROR_OUT_OF_DATE_KHR);
        assert_eq!(acquire_status_for_engine(VK_INCOMPLETE, false), VK_INCOMPLETE);
    }

    #[test]
    fn present_modes_are_asked_again_on_the_schedule_and_then_given_up() {
        let mut slept = Vec::new();
        let mut left = 2;
        let (rc, calls) = ask_with_retries(
            || if left > 0 { left -= 1; -13 } else { VK_SUCCESS },
            |ms| slept.push(ms),
        );
        assert_eq!((rc, calls, slept.as_slice()), (VK_SUCCESS, 3, &[100, 250][..]));

        let mut slept = Vec::new();
        let (rc, calls) = ask_with_retries(|| -13, |ms| slept.push(ms));
        assert_eq!((rc, calls, slept.iter().sum::<u64>()), (-13, 5, 1850));

        // Out of memory is not retried: a second ask cannot change it.
        let (rc, calls) = ask_with_retries(|| -2, |_| panic!("no pause"));
        assert_eq!((rc, calls), (-2, 1));
    }

    #[test]
    fn driver_versions_are_read_the_vendors_way() {
        // NVIDIA 550.163.01 packed 10.8.8.6.
        let nv = (550 << 22) | (163 << 14) | (1 << 6);
        assert_eq!(driver_version_text(VENDOR_NVIDIA, nv), "550.163.01");
        // Mesa 25.1.4 packed as an API version.
        let mesa = (25 << 22) | (1 << 12) | 4;
        assert_eq!(driver_version_text(0x8086, mesa), "25.1.4");
    }

    /// What nothing-set resolves to. Named rather than spelled out at each
    /// use, because the whole point of these tests is that the fallback is one
    /// decision made in one place.
    const DEFAULT: PresentModeChoice = PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR]);

    fn resolved(env: Option<&str>, flag: Option<(&str, &str)>) -> PresentModeChoice {
        resolve_present_mode(
            env.map(str::to_string),
            flag.map(|(s, v)| (s.to_string(), v.to_string())),
        )
        .0
    }

    /// **The default is MAILBOX, and it is latency that decides it.**
    ///
    /// This assertion has now been written three ways and the history is the
    /// useful part. It first said MAILBOX and called it "the behaviour Cordial
    /// has always had", which was true of the code and false of the machine --
    /// before this file had any present-mode handling the engine picked FIFO
    /// for itself, so MAILBOX was a change Cordial introduced. It was then
    /// flipped to FIFO on a power argument, reasoned and not measured. A user
    /// measured it inside the hour: "the mouse feels floaty and weird", and
    /// then the control, "switching back to Mailbox fixes the floaty fealing".
    ///
    /// So MAILBOX, because FIFO queues presents against the display clock and
    /// the cursor lags the hand by the queue depth. The power cost of MAILBOX
    /// is real and unmeasured here; `fifo` is one row away in Settings for
    /// anybody who would rather pay latency than battery.
    #[test]
    fn nothing_set_is_mailbox_because_fifo_measured_floaty() {
        assert_eq!(resolved(None, None), DEFAULT);
        assert_eq!(resolved(Some(""), None), DEFAULT);
        assert_eq!(
            resolved(None, None),
            PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR]),
            "spelled out once, so a change to DEFAULT cannot make this test agree with itself"
        );
    }

    /// Every mode the settings row offers must be reachable by name, or the
    /// row is decoration. `fifo` especially: it is no longer the default, so
    /// nothing else in this file would notice if it stopped resolving.
    #[test]
    fn every_mode_the_settings_row_offers_is_reachable_by_name() {
        // `Prefer` holds a `&'static [i32]`, so the expected values are
        // statics rather than a temporary built in the loop.
        const FIFO: &[i32] = &[VK_PRESENT_MODE_FIFO_KHR];
        const MAILBOX: &[i32] = &[VK_PRESENT_MODE_MAILBOX_KHR];
        const IMMEDIATE: &[i32] = &[VK_PRESENT_MODE_IMMEDIATE_KHR];
        for (name, want) in [("fifo", FIFO), ("mailbox", MAILBOX), ("immediate", IMMEDIATE)] {
            assert_eq!(resolved(Some(name), None), PresentModeChoice::Prefer(want), "{name}");
        }
    }

    #[test]
    fn uncapped_takes_the_untearing_one_first_and_falls_back_to_the_tearing_one() {
        // A plugin asking for an uncapped frame rate should not have to know
        // which modes this particular surface advertises. MAILBOX uncaps
        // without tearing; IMMEDIATE always exists.
        assert_eq!(
            resolved(Some("uncapped"), None),
            PresentModeChoice::Prefer(&[
                VK_PRESENT_MODE_MAILBOX_KHR,
                VK_PRESENT_MODE_IMMEDIATE_KHR
            ])
        );
    }

    #[test]
    fn a_plugin_can_ask_for_a_present_mode_without_being_given_the_swapchain() {
        // ADR-007 and ADR-020: the plugin contributes a value to a flag layer
        // and Cordial performs the effect. This is the whole of the mechanism
        // on the runtime's side.
        assert_eq!(
            resolved(None, Some(("plugin:fps-flex", "immediate"))),
            PresentModeChoice::Prefer(&[VK_PRESENT_MODE_IMMEDIATE_KHR])
        );
    }

    #[test]
    fn an_explicit_setting_beats_a_plugin_and_auto_does_not() {
        // The precedence `graphics.rs` established. Somebody who set the
        // variable — a measurement run, or the shell — must be able to
        // overrule a plugin they installed to do something else; somebody who
        // said "auto" said "you decide", not "ignore everything".
        assert_eq!(resolved(Some("fifo"), Some(("plugin:p", "immediate"))), 
                   PresentModeChoice::Prefer(&[VK_PRESENT_MODE_FIFO_KHR]));
        assert_eq!(
            resolved(Some("auto"), Some(("plugin:p", "immediate"))),
            PresentModeChoice::Prefer(&[VK_PRESENT_MODE_IMMEDIATE_KHR])
        );
    }

    #[test]
    fn the_control_for_a_measurement_is_still_reachable() {
        // `off` forwards whatever the engine asked for, which is the arm every
        // present-mode timing claim here needs beside it.
        assert_eq!(resolved(Some("off"), None), PresentModeChoice::Untouched);
        assert_eq!(resolved(Some("engine"), None), PresentModeChoice::Untouched);
    }

    #[test]
    fn a_value_nobody_understands_falls_back_rather_than_guessing() {
        // From either source. A misspelled mode must not silently become the
        // one whose name it is closest to.
        assert_eq!(resolved(Some("imediate"), None), DEFAULT);
        assert_eq!(resolved(None, Some(("plugin:p", "as-fast-as-possible"))), DEFAULT);
    }

    #[test]
    fn the_present_mode_key_is_cordials_own_and_never_reaches_roblox() {
        // `flag_layers::is_client_key` filters on the `Cordial` prefix,
        // so this name must keep it. A key that lost the prefix would be sent
        // to the engine as though it were a FastFlag.
        assert!(PRESENT_MODE_KEY.starts_with("Cordial"));
    }
}

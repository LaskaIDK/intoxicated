<p align="center">
  <img src="packaging/branding/intoxicated-logo.png" alt="Intoxicated" width="200">
</p>

<h1 align="center">Intoxicated</h1>

<p align="center">
  <strong>Roblox on FreeBSD. 100% native.</strong><br>
  No linuxulator. No emulator. No Wine. No Waydroid. Nothing under <code>/compat/linux</code>.<br>
  The official Roblox engine running as a real FreeBSD process.
</p>

<p align="center">
  <em>An independent project based on <a href="https://github.com/luohoa97/cordial">cordial</a>
  by <a href="https://github.com/luohoa97">luohoa97</a> and the Cordial contributors.
  GPL-3.0, the same licence as cordial.</em>
</p>

<p align="center">
  Bugs and feature requests go on
  <a href="https://github.com/neoppix/intoxicated/issues">this repo's issues</a>.
</p>

<p align="center"><em>A hobby project, not a commercial one. Please don't DMCA it.</em></p>

## What it is

Intoxicated loads Roblox's official **Android x86-64** engine directly on FreeBSD
through its own runtime: the AOSP bionic linker, a bionic-to-FreeBSD libc shim, a
JNI VM (libjnivm) in place of Android's, and a framework layer that answers the
engine's calls into Android.

**It runs native, all the way down.** The `intoxicated-run` binary is a native
FreeBSD ELF, not a linuxulator program. The graphics go through native FreeBSD
Vulkan or GLES2. The input goes through native X11. And `libroblox.so` itself, the
Linux/Android engine, is loaded and executed by the AOSP bionic linker as
native FreeBSD code, with FreeBSD-specific shims wherever the two ABIs disagree
(syscalls, `pthread`, `environ`, `/proc`, futexes). Nothing emulates Roblox and
nothing runs it under the Linux ABI. It talks to your GPU the way any native app
does.

The headline port work: Roblox's anticheat kicks for **reason 304** on FreeBSD,
because `libroblox.so` makes raw kernel-ABI syscalls the bionic setup can't route
cleanly. Intoxicated patches every raw syscall site in the engine to `ud2` (16 in
Roblox 2.748.1527; the sites are found automatically at load by disassembling the
library, and cached per build in `~/.cache/intoxicated/syscall-sites/`) and catches
the resulting `SIGILL`, routing each through `bionic_syscall`, so the anticheat
stops seeing the thing it was killing the client for. That fix is what makes any
of the rest matter.

## Get it running

This is a **hobby port** on FreeBSD, tested on FreeBSD
14.4-RELEASE with an NVIDIA GPU (RTX 40-series), native X11, and native Vulkan.

**Zero `/compat/linux` at runtime.** The engine reads Linux `/proc` and `/sys`;
every one of those reads (`meminfo`, `cpuinfo`, the process list the anticheat
scans, `self/{fd,auxv,status,maps}`, and the rest) is answered from FreeBSD's own
`sysctl`/`elf_aux_info`, not from linprocfs. There is no linuxulator and no
Linux-compat filesystem mount to set up. Verified with `ktrace` over a full
session (sign-in, join, deploy, play): **0** of 52,352 path lookups were under
`/compat/linux`.

### Install a package

Use an Intoxicated `.pkg` built for your FreeBSD major version and amd64.
As root, install the downloaded file (replace `VERSION` with its version):

```sh
pkg install ./intoxicated-VERSION.pkg
```

`pkg` installs the runtime dependencies too. The package includes the
`intoxicated` command, its private binaries, desktop entry, icon, manual page
and license notices. You do not need Rust, a source checkout or
`INTOXICATED_REPO` to run it. A working native GPU driver and X11 desktop
session are still required; the package does not configure your graphics
driver.

There is no official FreeBSD package repository for Intoxicated yet.
The package can be built locally with the instructions below; release
downloads must be published separately.

As your normal user, run:

```sh
intoxicated              # home page; downloads and verifies Roblox on first run
intoxicated <placeId>    # straight into a game
intoxicated '<link>'     # a roblox://, roblox-player or roblox.com game link
intoxicated --help       # usage, without starting or downloading Roblox
man intoxicated         # settings, paths and browser integration
```

The desktop entry is installed automatically. To make the browser's Play
button use it, run as your normal user. The environment overrides apply only
to this command and avoid xdg-mime's optional KDE helper, which can emit
`qtpaths: not found` on FreeBSD even when registration succeeds:

```sh
env -u KDE_SESSION_VERSION XDG_CURRENT_DESKTOP=X-Generic \
  xdg-mime default intoxicated.desktop \
  x-scheme-handler/roblox-player x-scheme-handler/roblox
```

For an Intoxicated update, install the newer `.pkg` with `pkg install` as
above. To update Roblox itself, close the client and run
`intoxicated --update-apk` as your normal user.

To uninstall, run as root:

```sh
pkg delete intoxicated
```

Your sign-in, settings and downloaded Roblox remain in your home directory.
No Roblox files are included in the package.

### Build a package from source

On native FreeBSD amd64, install the build and runtime dependencies as root:

```sh
pkg install git rust cmake pkgconf jq libepoll-shim libX11 libXi libXinerama vulkan-loader libglvnd xdg-utils desktop-file-utils
```

As your normal user:

```sh
git clone --recurse-submodules https://github.com/neoppix/intoxicated
cd intoxicated
make package
```

For an existing checkout, run `git submodule update --init --recursive` first.
`make package` builds both release binaries and creates
`target/packages/FreeBSD-<major>-amd64/intoxicated-<version>.pkg` and a SHA-256
checksum file. It prints the exact installation command. Build and package
creation do not require root; only the final `pkg install` does. You can
remove the checkout after installation.

`make test` runs the release workspace tests. Package publishers should also
run the load and in-game checks in `AGENTS.md`, build on the oldest FreeBSD
release they intend to support, and distribute the matching source revision
and license notices alongside the package. Packages record the build host's
ABI, OS version and runtime dependency versions.

For development, `packaging/freebsd/intoxicated` can run directly from the
checkout from any working directory. `INTOXICATED_REPO=/path/to/checkout`
selects a different checkout's release binaries explicitly. The installed
package normally uses `/usr/local/libexec/intoxicated`; it never needs to
build a download helper on first launch.

Audio uses FreeBSD's OSS (`/dev/dsp`) directly, with no extra audio package.
Set `INTOXICATED_AUDIO_DEVICE=/dev/dspN` to select another sound device.

A join link is turned into `roblox://experiences/start?placeId=<id>`, plus the
server or private-server code it names, and handed to the engine once the home
page is up. roblox.com's Play link carries a one-time sign-in ticket; it is
dropped, never passed to the engine and never printed, and the launcher runs
itself again with the rewritten link so the ticket does not stay in its
arguments. A link that names no place, is to another site, or carries a
malformed server id or code is refused (exit 2) and nothing of it reaches the
engine. The launcher sets `INTOXICATED_DEEPLINK_RETRY=1`, which re-publishes a
link nothing answered (once a second, at most 40 times) and stops at the first
`Game.launch`. For testing: `INTOXICATED_DEEPLINK_NO_PUBLISH=1` holds the link
without publishing it (the client stays on the home page),
`INTOXICATED_DEEPLINK_PROBE=1` lets devctl's `bussub` print payloads, and
`INTOXICATED_WEBVIEW_TEST=<url>` publishes one synthetic `openWindow`.

Intoxicated does **not** ship Roblox and never will. When no build is present the
launcher fetches the official Android x86-64 build (about 240 MB) from APKPure, a
third-party mirror, and **refuses anything not signed by Roblox's own
certificate**, so a tampered download is caught rather than trusted. It keeps it
in `~/.cache/intoxicated/apk` and fetches it again if that is ever cleared.

Your sign-in, settings and Roblox's own storage live in the profile,
`~/.local/share/intoxicated/profiles/default`. Earlier versions kept the build
in `~/.cache/cordial-apk-new` and the profile under `~/.cache/cordial-agent-play`;
the launcher moves both to the new places on its first run.

As on Android, the engine is told this machine's IPv4 addresses when it asks
(`NetworkUtils.getPublicIPv4Addresseses`): every interface but loopback, so a
LAN address too. Nothing is sent to find them.

Roblox's assets are read straight out of the APK. The only one written to disk is
the CA bundle, in `~/.cache/intoxicated/assets`. Earlier versions unpacked every
asset into `~/.cache/cordial/assets` (about 67 MB); nothing uses that directory
any more and it can be deleted.

The engine looks for Android system fonts under `/system/fonts`; the client
answers from `~/.cache/intoxicated/system`, a tree of links to the fonts in
`/usr/local/share/fonts`, `~/.local/share/fonts` and `~/.fonts`. Earlier
versions built it in `~/.cache/cordial/system` and kept Roblox's client
settings in `~/.cache/cordial/clientsettings.json`; the client moves each to
`~/.cache/intoxicated` on its first run, only if the new one does not exist
yet, and removes `~/.cache/cordial` if nothing else is left in it.

The launcher also keeps two flags in your profile's `flags.json`, adding each
only if it is missing so a value you set by hand wins:

- `DFIntTaskSchedulerTargetFps=9999` lifts Roblox's 60 fps Android cap.
  `INTOXICATED_FPS=<n>` picks another value, `INTOXICATED_FPS=off` skips it.
- `FIntRenderForceVideoMemorySize` raises the Android build's fixed 64 MB video
  memory budget to 1.5 GiB. `INTOXICATED_VIDEO_MEMORY=<bytes>` or `=off`.

The launcher defaults `INTOXICATED_KEEP_FLAGS=off`: it delivers the settings
at startup without re-applying the full document every five seconds. In a
measured session, those repeated calls grew from about 50 ms at startup to
1500 ms after 80 minutes; seven consecutive calls in a later capture matched
seven 360-440 ms frame gaps. INFERRED: disabling the loop should remove this
source of recurring stalls; the changed default has not yet been compared
in game. This takes effect on the next launch. Roblox's own flag refresh may
restore the 60 fps cap. `INTOXICATED_KEEP_FLAGS=on` restores the old loop.
Direct runs of `intoxicated-run` still require `INTOXICATED_KEEP_FLAGS=off`
to disable it.

`/usr/local/libexec/intoxicated/intoxicated-run --help` lists the client's options and
environment switches. Among them, `INTOXICATED_RESOLUTION=<w>x<h>` sets the
render size (1280x720 by default; a fullscreen monitor overrides it) and
`INTOXICATED_FILES_DIR=<dir>` moves Roblox's data out of the profile. Every
switch that earlier versions read under a `CORDIAL_*` name (the last two were
`CORDIAL_TRACE_TEXT` and `CORDIAL_SECRET_STORE`) is now read only under its
`INTOXICATED_*` one; an old name on its own is reported once and ignored. The
same goes for the client's own keys in `flags.json`, now
`IntoxicatedGraphicsBackend` and `IntoxicatedPresentMode`: one still spelled
`Cordial...` is kept from the engine, reported once and ignored. The client no
longer runs `nvidia-settings` to force NVIDIA's PowerMizer to maximum
performance (the setting did not hold on FreeBSD's driver and cost about 0.1 s
of every start), so `INTOXICATED_GPU_MAXPERF` is gone, and the early client
settings are always sent, so `INTOXICATED_EARLY_SETTINGS` is no longer needed.

When the disk holding the profile's Roblox data runs short, the client says so:
below 2 GiB free as it hands Roblox its window, below 512 MiB again when the
run ends. The engine itself never reports a full disk.

A new Roblox build can import symbols Intoxicated does not answer yet; if
`intoxicated` reports `cannot locate symbol`, that is what happened. The raw
syscall sites the anticheat fix needs are found automatically for every build.

## Status: early, but it plays

Reason-304 is solved, so the client stays in the game. Sign-in, loading a game,
moving around, mouse and keyboard (including shift-lock, Ctrl+A/C/X/V and real
clipboard), uncapped framerate, held-key input, and audio all work. Keys reach
the game by their position on any keyboard layout, with any modifiers held
(sprint plus a number key, Shift+Tab, the keypad), and chat takes accented
letters and dead keys. Meshes load at
full detail, and on NVIDIA, whose Vulkan driver has no ETC2 textures, Intoxicated
decodes them itself so the textures the engine would otherwise drop are drawn.

The ETC2 decode runs across several cores: a deploy in Frontlines that used to
drop to 1-2 fps while new textures streamed in now holds frame intervals under
14 ms, and the full 48 MB map load decodes in about 50 ms behind the loading
screen. `intoxicated <placeId>` joins the place directly.
Game audio goes straight to OSS with about 10 ms of device latency, so it works
without PulseAudio and sounds land in time with what is on screen.
Keys reach the game by their physical position, so Shift plus a number switches
weapons while sprinting and non-US layouts work, and mouse motion always
arrives before the click that follows it, so a flick and a shot land in order.

Known problems:

- The FPS override can reset to 60 after Roblox refreshes its flags. The
  launcher disables periodic settings re-application because it causes
  recurring stalls that grow during long sessions.
- Voice chat is unimplemented. Game controllers are not supported yet: the old
  support read Linux-only joystick paths and never found a device on FreeBSD,
  so it was removed; native FreeBSD (evdev) support is still to be written.

## Credit and license

Intoxicated is an independent project based on
**[cordial](https://github.com/luohoa97/cordial)** by
**[luohoa97](https://github.com/luohoa97)** and the Cordial contributors, whose
runtime and architecture it started from. Code adapted from cordial and from other
projects is credited where it is used.

Licensed **GPL-3.0-or-later**, the same as cordial. See [`LICENSE`](LICENSE) and
[`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md). Roblox and the Roblox engine
are the property of Roblox Corporation and are not redistributed here.

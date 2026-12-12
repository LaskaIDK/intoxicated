#!/bin/sh
# Build a pkg archive from the release binaries without installing on the host.
# INFERRED: gameplay from a packaged install still needs a devctl session.
set -eu
umask 022
[ "$(uname -s)" = FreeBSD ] && [ "$(uname -m)" = amd64 ] || {
  echo "intoxicated: packaging requires native FreeBSD amd64" >&2
  exit 1
}
repo=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd -P)
cd "$repo"
for tool in cargo jq pkg install gzip; do
  command -v "$tool" >/dev/null || {
    echo "intoxicated: missing build tool: $tool (see README.md)" >&2
    exit 1
  }
done
# Use Cargo's own metadata, including CARGO_TARGET_DIR when configured.
metadata=$(cargo metadata --no-deps --format-version 1 --locked)
version=$(printf '%s' "$metadata" | jq -er '.packages[] | select(.name == "intoxicated-runtime") | .version')
target=$(printf '%s' "$metadata" | jq -er '.target_directory')
for binary in intoxicated-run intoxicated-fetch; do
  [ -x "$target/release/$binary" ] || {
    echo "intoxicated: $binary is missing; run make package" >&2
    exit 1
  }
done
abi=$(pkg config ABI)
osversion=$(sysctl -n kern.osreldate)
out="$target/packages/$(printf '%s' "$abi" | tr : -)"
mkdir -p "$out"
work=$(mktemp -d "$target/intoxicated-package.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
stage="$work/stage"
prefix="$stage/usr/local"
mkdir -p "$work/meta"
# Include dlopen dependencies: ldd alone cannot see X11, EGL or Vulkan.
# Query one at a time so a missing package cannot silently disappear.
: > "$work/deps"
for dep in libepoll-shim libX11 libXi libXinerama vulkan-loader libglvnd jq xdg-utils desktop-file-utils; do
  pkg query '%n %o %v' "$dep" >> "$work/deps" || {
    echo "intoxicated: missing runtime dependency $dep; install it with pkg install $dep" >&2
    exit 1
  }
done
jq -Rn '[inputs | split(" ") | {key: .[0], value: {origin: .[1], version: .[2]}}] | from_entries' < "$work/deps" > "$work/deps.json"
install -d "$prefix/bin" "$prefix/libexec/intoxicated" \
  "$prefix/share/applications" "$prefix/share/pixmaps" \
  "$prefix/share/man/man1" "$prefix/share/doc/intoxicated" \
  "$prefix/share/licenses/intoxicated"
install -m 755 packaging/freebsd/intoxicated "$prefix/bin/intoxicated"
install -m 755 "$target/release/intoxicated-run" "$target/release/intoxicated-fetch" "$prefix/libexec/intoxicated/"
install -m 644 packaging/freebsd/intoxicated.desktop "$prefix/share/applications/"
install -m 644 packaging/branding/intoxicated-logo.png "$prefix/share/pixmaps/intoxicated.png"
gzip -cn packaging/freebsd/intoxicated.1 > "$prefix/share/man/man1/intoxicated.1.gz"
install -m 644 README.md "$prefix/share/doc/intoxicated/"
install -m 644 LICENSE NOTICE THIRD-PARTY-NOTICES.md "$prefix/share/licenses/intoxicated/"
jq -n --arg version "$version" --arg abi "$abi" --arg osversion "$osversion" \
  --slurpfile deps "$work/deps.json" --rawfile message packaging/freebsd/pkg-message '
  {
    name: "intoxicated",
    version: $version,
    origin: "games/intoxicated",
    comment: "Native FreeBSD Roblox client",
    desc: "Runs the official Roblox Android x86-64 engine natively on FreeBSD. Roblox is downloaded and signature-verified on first launch, not included in this package.",
    www: "https://github.com/neoppix/intoxicated",
    maintainer: "neoppix@users.noreply.github.com",
    prefix: "/usr/local",
    abi: $abi,
    arch: $abi,
    annotations: {FreeBSD_version: $osversion},
    licenselogic: "single",
    licenses: ["GPLv3+"],
    deps: $deps[0],
    messages: [{message: $message, type: "install"}],
    scripts: {
      "post-install": "/usr/local/bin/update-desktop-database -q /usr/local/share/applications || :",
      "post-deinstall": "/usr/local/bin/update-desktop-database -q /usr/local/share/applications || :"
    }
  }' > "$work/meta/+MANIFEST"
pkg create -m "$work/meta" -p packaging/freebsd/pkg-plist -r "$stage" -o "$out"
archive="$out/intoxicated-$version.pkg"
(cd "$out" && sha256 "intoxicated-$version.pkg") > "$archive.sha256"
printf '\nPackage: %s\nInstall as root: pkg install %s\nRemove as root: pkg delete intoxicated\n' "$archive" "$archive"

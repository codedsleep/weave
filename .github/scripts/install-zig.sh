#!/bin/sh
# Install the Zig that libghostty-vt is built with.
#
# The emulator is a C library compiled from Ghostty's source by its Rust
# binding's build script, and that script runs `zig build`. Ghostty builds
# with one Zig minor version and no other, so the version is pinned here, in
# the one place every workflow gets it from.
#
# The tarball comes from ziglang.org and is checked against the hash
# published in https://ziglang.org/download/index.json before it is unpacked.
set -eu

ZIG_VERSION=0.17.1
ZIG_SHA256=3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a

name="zig-x86_64-linux-${ZIG_VERSION}"
dest="${RUNNER_TEMP:-/tmp}/zig"

mkdir -p "$dest"
curl -fsSL --retry 3 -o "$dest/zig.tar.xz" \
    "https://ziglang.org/download/${ZIG_VERSION}/${name}.tar.xz"
echo "${ZIG_SHA256}  $dest/zig.tar.xz" | sha256sum -c -
tar -xJf "$dest/zig.tar.xz" -C "$dest"
rm "$dest/zig.tar.xz"

"$dest/$name/zig" version

if [ -n "${GITHUB_PATH:-}" ]; then
    echo "$dest/$name" >> "$GITHUB_PATH"
else
    echo "zig is at $dest/$name; add it to PATH"
fi

#!/usr/bin/env bash
# Run after cargo build --locked --release -p eq-launcher on Ubuntu x86-64.
# Set NOTICES to the reviewed notice tree and EQ_LAUNCHER_COMMIT to the build SHA.
set -euo pipefail
export LC_ALL=C
die() { printf '%s\n' "$*" >&2; exit 1; }
[[ $# == 2 ]] || die "Usage: bash tools/package_appimage.sh BINARY /absolute/output.AppImage"
[[ $(uname -sm) == "Linux x86_64" ]] || die "Requires Linux x86-64"
[[ $1 != "" && -f $1 && -x $1 && ! -L $1 ]] || die "Expected an executable launcher"
[[ $2 == /*.AppImage && ! -e $2 && ! -L $2 ]] || die "Choose a new absolute .AppImage path"
: "${EQ_LAUNCHER_COMMIT:?Set EQ_LAUNCHER_COMMIT to the launcher source SHA}"
: "${NOTICES:?Set NOTICES to the reviewed notices directory}"
[[ $EQ_LAUNCHER_COMMIT =~ ^[0-9a-f]{40}$ ]] || die "Expected a full EQ_LAUNCHER_COMMIT"
[[ -d $NOTICES && ! -L $NOTICES ]] || die "Set NOTICES to the reviewed notices directory"
binary=$(realpath -- "$1")
notices=$(realpath -- "$NOTICES")
assets=$(cd -- "$(dirname -- "$0")/appimage" && pwd -P)
output=$2
[[ -z $(find "$notices" ! -type f ! -type d -print -quit) ]] || die "Notices must contain only ordinary files and directories"
[[ -n $(find "$notices" -type f -size +0c -print -quit) ]] || die "Empty notices directory"
if [[ -f $notices/SOURCE_COMMIT ]]; then
    [[ $(<"$notices/SOURCE_COMMIT") == "$EQ_LAUNCHER_COMMIT" ]] || die "Notice commit mismatch"
fi

# Stage alongside the output for atomic, no-replace publication after testing.
work=$(mktemp -d "$(dirname -- "$output")/.eq-appimage.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
[[ $work/ != "$notices/"* ]] || die "Keep build outputs outside the notices directory"
cd "$work"
expected=$(timeout 15 "$binary" --version)
version_pattern='^eq-launcher ([0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?) '
[[ $expected =~ $version_pattern && $expected == *" (git $EQ_LAUNCHER_COMMIT, x86_64-unknown-linux-gnu)" ]] ||
    die "Unexpected launcher version or target: $expected"
window_title="EQ Launcher v${BASH_REMATCH[1]}"

# Fetch immutable upstream releases. Supply the runtime explicitly so
# appimagetool cannot silently retrieve the moving continuous build.
fetch() {
    curl --disable --proto '=https' --proto-redir '=https' --fail --location \
        --silent --show-error --retry 3 --max-time 120 --output "$1" "$2"
    printf '%s  %s\n' "$3" "$1" | sha256sum --check --strict -
}
fetch appimagetool https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage \
    ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
fetch runtime https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64 \
    2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
# Both executable tools have passed their independent digest checks.
chmod 755 appimagetool runtime

install -Dm755 "$binary" AppDir/usr/bin/eq-launcher
ln -s usr/bin/eq-launcher AppDir/AppRun
install -Dm644 "$assets/eq-launcher.desktop" AppDir/usr/share/applications/eq-launcher.desktop
install -Dm644 "$assets/eq-launcher.svg" AppDir/usr/share/icons/hicolor/scalable/apps/eq-launcher.svg
ln -s usr/share/applications/eq-launcher.desktop AppDir/eq-launcher.desktop
ln -s usr/share/icons/hicolor/scalable/apps/eq-launcher.svg AppDir/eq-launcher.svg
doc=AppDir/usr/share/doc
mkdir -p "$doc/eq-launcher" "$doc/appimage-runtime"
cp -R -- "$notices/." "$doc/eq-launcher/"
# Include the runtime's static LGPL library, matching source, original
# modifications and relink inputs in the same image as its executable.
rt=$doc/appimage-runtime
mkdir -p "$rt/source"
fetch "$rt/source/type2-runtime.tar.gz" \
    https://codeload.github.com/AppImage/type2-runtime/tar.gz/dd6cebedcbddde9c82f89b011e8e1d40b6e43868 \
    f5fec23be76e50e2445ed2d018bac49b367490fc483c62c4637e99ec705d27ba
fetch "$rt/source/fuse-3.15.0.tar.xz" \
    https://github.com/libfuse/libfuse/releases/download/fuse-3.15.0/fuse-3.15.0.tar.xz \
    70589cfd5e1cff7ccd6ac91c86c01be340b227285c5e200baa284e401eea2ca0
fetch "$rt/source/squashfuse-0.5.2.tar.gz" \
    https://github.com/vasi/squashfuse/archive/0.5.2.tar.gz \
    db0238c5981dabbd80ee09ae15387f390091668ca060a7bc38047912491443d3
tar -xOf "$rt/source/type2-runtime.tar.gz" --wildcards '*/LICENSE' > "$rt/LICENSE"
tar -xOf "$rt/source/type2-runtime.tar.gz" --wildcards '*/src/runtime/runtime.c' |
    sed -n '1,33p' > "$rt/runtime-copyright.txt"
for name in LICENSE LGPL2.txt AUTHORS; do
    tar -xOf "$rt/source/fuse-3.15.0.tar.xz" "fuse-3.15.0/$name" > "$rt/libfuse-$name"
done
tar -xOf "$rt/source/squashfuse-0.5.2.tar.gz" squashfuse-0.5.2/LICENSE > "$rt/squashfuse-LICENSE"
fetch "$rt/mimalloc-LICENSE" https://raw.githubusercontent.com/microsoft/mimalloc/v2.1.7/LICENSE \
    19c99805e7a44a34b297a75d1edea9985e300066dfc024d5c99d4236d4573b5d
fetch "$rt/zlib-LICENSE" https://raw.githubusercontent.com/madler/zlib/v1.3.1/LICENSE \
    845efc77857d485d91fb3e0b884aaa929368c717ae8186b66fe1ed2495753243
fetch "$rt/zstd-LICENSE" https://raw.githubusercontent.com/facebook/zstd/v1.5.6/LICENSE \
    7055266497633c9025b777c78eb7235af13922117480ed5c674677adc381c9d8
fetch musl.tar.gz https://distfiles.alpinelinux.org/distfiles/v3.21/musl-1.2.5.tar.gz \
    a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4
tar -xOf musl.tar.gz musl-1.2.5/COPYRIGHT > "$rt/musl-COPYRIGHT"
install -m644 "$assets/RUNTIME.md" "$rt/README.md"

# Both build and smoke tests work without a FUSE mount.
image=$work/eq-launcher.AppImage
ARCH=x86_64 ./appimagetool --appimage-extract-and-run --no-appstream \
    --runtime-file "$work/runtime" AppDir "$image"
chmod 755 "$image"
timeout 30 "$image" --appimage-extract >/dev/null
cmp "$binary" squashfs-root/usr/bin/eq-launcher
diff -r -- "$notices" squashfs-root/usr/share/doc/eq-launcher
diff -r -- "$rt" squashfs-root/usr/share/doc/appimage-runtime
[[ $(timeout 15 ./squashfs-root/AppRun --version) == "$expected" ]] || die "Extracted version mismatch"
[[ $(timeout 30 "$image" --appimage-extract-and-run --version) == "$expected" ]] || die "AppImage version mismatch"

# A fresh profile cannot auto-select a game, proxy, or user settings.
if command -v xvfb-run >/dev/null && command -v xwininfo >/dev/null; then
    export HOME=$work/home XDG_CONFIG_HOME=$work/config XDG_DATA_HOME=$work/data
    export XDG_CACHE_HOME=$work/cache XDG_RUNTIME_DIR=$work/runtime-dir
    mkdir -m700 "$HOME" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME" "$XDG_RUNTIME_DIR"
    unset WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS
    export LIBGL_ALWAYS_SOFTWARE=1 GDK_BACKEND=x11
    timeout --kill-after=5s 30s xvfb-run -a -s '-screen 0 1280x800x24 -nolisten tcp' \
        bash "$assets/check_window.sh" "$work/squashfs-root/AppRun" "$window_title"
else
    echo 'GUI smoke skipped. Install xvfb, xauth and x11-utils to enable it.' >&2
fi

ln -T -- "$image" "$output"
printf 'Packaged %s\n' "$expected"
sha256sum -- "$output"

#!/usr/bin/env bash
# Builds the Debian packages, and of the prod flavour also the AppImage. It happens in Ubuntu 22.04, because a program
# runs only where the C library is at least as new as the one it was built with.
# Usage: packaging/build-linux.sh [prod|dev]   without an argument: both. The result is in target/packages.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ ${1:-} != --inside ]]; then
    flavours=("${@:-prod dev}")
    mkdir -p target/packages target/package-cache
    docker build -q -t forma-build - < packaging/Dockerfile > /dev/null
    exec docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -e CARGO_HOME=/cache/cargo -e CARGO_TARGET_DIR=/cache/target \
        -v "$PWD:/src:ro" -v "$PWD/target/packages:/out" -v "$PWD/target/package-cache:/cache" -w /src \
        forma-build packaging/build-linux.sh --inside ${flavours[*]}
fi

shift
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
for flavour in "$@"; do
    case $flavour in
        prod) app=forma title=Forma features=() ;;
        dev) app=forma-dev title="Forma Dev" features=(--features dev) ;;
        *) echo "Unknown flavour $flavour. Use prod or dev" >&2; exit 1 ;;
    esac
    cargo build --release --locked "${features[@]}"

    root=$(mktemp -d)
    chmod 755 "$root"
    install -Dsm755 "$CARGO_TARGET_DIR/release/forma" "$root/usr/bin/$app"
    install -Dm644 assets/logo/kit/icon-512.png "$root/usr/share/icons/hicolor/512x512/apps/$app.png"
    install -Dm644 assets/logo/kit/icon-192.png "$root/usr/share/icons/hicolor/192x192/apps/$app.png"
    install -Dm644 LICENSE "$root/usr/share/doc/$app/copyright"
    install -d "$root/usr/share/applications" "$root/DEBIAN"
    cat > "$root/usr/share/applications/$app.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=$title
Comment=Run Android devices in their own window
Exec=$app app
Icon=$app
StartupWMClass=$app
Categories=Development;Emulator;
EOF
    # Libraries that the program links to, with the versions it needs.
    mkdir -p "$root/debian"
    touch "$root/debian/control"
    linked=$(cd "$root" && dpkg-shlibdeps -O "usr/bin/$app" 2>/dev/null | sed 's/^shlibs:Depends=//')
    rm -r "$root/debian"
    # The window loads these while it runs, so no tool finds them.
    window="libwayland-client0, libwayland-egl1, libxkbcommon0, libxkbcommon-x11-0, libx11-xcb1, libxcursor1, libxrandr2, libvulkan1, mesa-vulkan-drivers, libegl1, libgl1"
    # Google's engine comes as a download and needs these from the system.
    engine="libpulse0, libdbus-1-3, libdrm2, libexpat1, libbsd0, libice6, libsm6, libnspr4, libnss3, libpng16-16t64 | libpng16-16, libuuid1, libx11-6, libxcb1, libxext6, libxi6, libxkbfile1, zlib1g"
    cat > "$root/DEBIAN/control" <<EOF
Package: $app
Version: ${version/-/"~"}
Architecture: amd64
Maintainer: aiyu-ayaan <aiyu-ayaan@users.noreply.github.com>
Section: devel
Priority: optional
Homepage: https://github.com/aiyu-ayaan/Forma
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: $linked, $window, $engine, adb | google-android-platform-tools-installer, ca-certificates
Recommends: xdg-desktop-portal
Description: Run Android devices in their own window ($flavour)
 $title downloads Android system images from Google and runs them as devices,
 each in a compact window or headless, from the app, the command line or MCP.
EOF
    dpkg-deb --root-owner-group --build "$root" "/out/${app}_${version}_amd64.deb"

    if [[ $flavour == prod ]]; then
        rm -r "$root/DEBIAN"
        ln -s usr/bin/$app "$root/AppRun"
        cp "$root/usr/share/applications/$app.desktop" "$root/"
        cp assets/logo/kit/icon-512.png "$root/$app.png"
        ln -s $app.png "$root/.DirIcon"
        # An AppImage is its runtime with the packed files behind it.
        image="/out/Forma-$version.AppImage"
        mksquashfs "$root" "$root.fs" -root-owned -noappend -comp zstd -quiet -no-progress
        cat /opt/appimage-runtime "$root.fs" > "$image"
        chmod 755 "$image"
        rm "$root.fs"
    fi
    rm -r "$root"
done

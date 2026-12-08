#!/usr/bin/env bash
# Baut Rivet-Pakete für möglichst viele Linux-Systeme nach dist/:
#   rivet-<ver>-x86_64.pkg.tar.zst   Arch, CachyOS, Manjaro, EndeavourOS (pacman -U)
#   rivet_<ver>_amd64.deb            Debian 11+, Ubuntu 20.04+, Mint, Pop!_OS (apt install ./…)
#   rivet-<ver>-1.x86_64.rpm         Fedora, openSUSE, RHEL/Alma/Rocky 9 (dnf/zypper install ./…)
#   rivet-<ver>-x86_64-linux.tar.gz  alle anderen (./install.sh)
# Das Programm wird in Debian 11 gebaut (glibc 2.31) und läuft damit auf allen Systemen mit glibc ≥ 2.30.
# Voraussetzungen: docker; für das Arch-Paket zusätzlich makepkg.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
DIST=$ROOT/dist
STAGE=$DIST/stage
CARGO_CACHE=${CARGO_CACHE:-$HOME/.cache/rivet-cargo}
mkdir -p "$CARGO_CACHE"
rm -rf "$DIST"
mkdir -p "$STAGE"

echo "== Programm bauen (Debian 11, glibc 2.31)"
docker run --rm -u "$(id -u):$(id -g)" -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/app/target/compat \
    -v "$CARGO_CACHE":/cargo -v "$ROOT":/app -w /app rust:1-bullseye cargo build --release --locked
BIN=$ROOT/target/compat/release/rivet

echo "== Dateibaum"
install -Dm755 "$BIN" "$STAGE/usr/bin/rivet"
install -Dm644 packaging/rivet.desktop "$STAGE/usr/share/applications/rivet.desktop"
for s in 128 256 512; do
    install -Dm644 "assets/rivet-icon-$s.png" "$STAGE/usr/share/icons/hicolor/${s}x${s}/apps/rivet.png"
done
install -Dm644 assets/rivet-icon.svg "$STAGE/usr/share/icons/hicolor/scalable/apps/rivet.svg"
install -Dm644 LICENSE "$STAGE/usr/share/licenses/rivet/LICENSE"
install -Dm644 assets/fonts/OFL-Inter.txt "$STAGE/usr/share/licenses/rivet/OFL-Inter.txt"
install -Dm644 assets/fonts/OFL-SpaceGrotesk.txt "$STAGE/usr/share/licenses/rivet/OFL-SpaceGrotesk.txt"
install -Dm644 README.md "$STAGE/usr/share/doc/rivet/README.md"
install -Dm644 config.example.toml "$STAGE/usr/share/doc/rivet/config.example.toml"

# Bibliotheken, die winit/glow zur Laufzeit per dlopen laden, und optionale Werkzeuge
DESC="Schneller, stabiler Mail-Client (IMAP/SMTP) mit Push und Anhängen"

echo "== Universal-Archiv"
TGZ=rivet-$VER-x86_64-linux
mkdir -p "$DIST/$TGZ"
cp -a "$STAGE/usr" "$DIST/$TGZ/"
install -m755 packaging/install-release.sh "$DIST/$TGZ/install.sh"
tar -C "$DIST" --owner=0 --group=0 -czf "$DIST/$TGZ.tar.gz" "$TGZ"
rm -rf "${DIST:?}/$TGZ"

echo "== .deb und .rpm"
docker run --rm -v "$DIST":/dist -v "$ROOT/packaging":/pkg:ro -e VER="$VER" -e DESC="$DESC" \
    -e UID_="$(id -u)" -e GID_="$(id -g)" debian:bookworm-slim bash -euc '
    apt-get update -qq && apt-get install -y -qq rpm >/dev/null
    # --- deb
    D=/tmp/deb; cp -a /dist/stage $D; mkdir -p $D/DEBIAN
    SIZE=$(du -sk $D/usr | cut -f1)
    cat > $D/DEBIAN/control <<EOF
Package: rivet
Version: $VER
Architecture: amd64
Maintainer: Rivet <rivet@localhost>
Installed-Size: $SIZE
Priority: optional
Depends: libc6 (>= 2.30), libgcc-s1, libgl1, libegl1, libxkbcommon0, libxkbcommon-x11-0, libx11-6, libx11-xcb1, libxcursor1, libxrandr2, libxi6, libwayland-client0
Recommends: libwebkit2gtk-4.1-0, bubblewrap, xdg-utils, xdg-desktop-portal
Section: mail
Description: $DESC
 Mehrere Konten mit gemeinsamem Posteingang, Push per IMAP IDLE,
 HTML-Mails originalgetreu (WebKitGTK) mit Schutz vor externen Inhalten,
 Anhänge, Regeln mit automatischer Antwort und Farbschemata.
EOF
    dpkg-deb --root-owner-group -Zxz --build $D /dist/rivet_${VER}_amd64.deb >/dev/null
    # --- rpm
    mkdir -p /tmp/rpm/SPECS
    sed -e "s/@VER@/$VER/g" -e "s|@DESC@|$DESC|g" /pkg/rivet.spec > /tmp/rpm/SPECS/rivet.spec
    rpmbuild -bb --quiet --define "_topdir /tmp/rpm" --define "stage /dist/stage" /tmp/rpm/SPECS/rivet.spec
    cp /tmp/rpm/RPMS/x86_64/*.rpm /dist/
    chown "$UID_:$GID_" /dist/*.deb /dist/*.rpm
'

echo "== Arch/CachyOS"
mkdir -p "$DIST/arch"
cp "$DIST/$TGZ.tar.gz" "$DIST/arch/"
sed -e "s/@VER@/$VER/g" -e "s|@DESC@|$DESC|g" packaging/PKGBUILD.in > "$DIST/arch/PKGBUILD"
(cd "$DIST/arch" && PKGDEST="$DIST" makepkg -f --cleanbuild --noconfirm >/dev/null)
rm -rf "$DIST/arch" "$STAGE"

echo "== Fertig:"
ls -lh "$DIST"

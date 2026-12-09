#!/bin/sh
# Installiert rivet für den aktuellen Benutzer (~/.local).
set -eu
cd "$(dirname "$0")/.."
# Ein Paket (/usr/bin/rivet) und diese Installation würden sich verdecken: ~/.local/bin steht im PATH vorn
if [ -x /usr/bin/rivet ] && [ "${1:-}" != "--force" ]; then
  echo "Rivet ist schon als Paket installiert (/usr/bin/rivet). Die Kopie in ~/.local würde es verdecken." >&2
  echo "Paket aktualisieren statt dessen, oder mit --force trotzdem installieren." >&2
  exit 1
fi
cargo build --release
install -Dm755 target/release/rivet           "$HOME/.local/bin/rivet"
install -Dm644 packaging/rivet.desktop        "$HOME/.local/share/applications/rivet.desktop"
install -Dm644 assets/rivet-icon.svg          "$HOME/.local/share/icons/hicolor/scalable/apps/rivet.svg"
for s in 16 24 32 48 64 128 256 512; do
  install -Dm644 "assets/rivet-icon-$s.png"  "$HOME/.local/share/icons/hicolor/${s}x${s}/apps/rivet.png"
done
gtk-update-icon-cache -q "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
echo "Fertig. Konfiguration: ~/.config/rivet/config.toml (Vorlage: config.example.toml)"

#!/bin/sh
# Rivet ohne Paketmanager installieren.
#   ./install.sh            → systemweit nach /usr/local (fragt nach sudo)
#   ./install.sh --user     → nur für dich nach ~/.local
#   ./install.sh --uninstall [--user]
set -eu
cd "$(dirname "$0")"
PREFIX=/usr/local SUDO=sudo MODE=install
for a in "$@"; do
    case $a in
        --user) PREFIX=$HOME/.local SUDO= ;;
        --uninstall) MODE=uninstall ;;
        *) echo "Unbekannte Option: $a" >&2; exit 1 ;;
    esac
done
[ "$(id -u)" = 0 ] && SUDO=
FILES=$(cd usr && find . -type f | sed 's|^\./||')
if [ $MODE = uninstall ]; then
    for f in $FILES; do $SUDO rm -f "$PREFIX/$f"; done
    $SUDO rmdir "$PREFIX/share/doc/rivet" 2>/dev/null || true
    echo "Rivet entfernt aus $PREFIX"
else
    for f in $FILES; do
        mode=644; [ "$f" = bin/rivet ] && mode=755
        $SUDO install -Dm$mode "usr/$f" "$PREFIX/$f"
    done
    echo "Rivet installiert nach $PREFIX"
    case ":$PATH:" in *":$PREFIX/bin:"*) ;; *) echo "Hinweis: $PREFIX/bin ist nicht in PATH." ;; esac
fi
$SUDO gtk-update-icon-cache -q "$PREFIX/share/icons/hicolor" 2>/dev/null || true
$SUDO update-desktop-database -q "$PREFIX/share/applications" 2>/dev/null || true

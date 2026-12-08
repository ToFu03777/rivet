Name:           rivet
Version:        @VER@
Release:        1
Summary:        @DESC@
License:        MIT
BuildArch:      x86_64
AutoReqProv:    no
Recommends:     libwebkit2gtk-4.1.so.0()(64bit), /usr/bin/bwrap, /usr/bin/xdg-open
# Sonames statt Paketnamen: gilt für Fedora, RHEL-Klone und openSUSE gleichermaßen
Requires:       libc.so.6(GLIBC_2.30)(64bit), libgcc_s.so.1()(64bit)
Requires:       libGL.so.1()(64bit), libEGL.so.1()(64bit), libwayland-client.so.0()(64bit)
Requires:       libxkbcommon.so.0()(64bit), libxkbcommon-x11.so.0()(64bit)
Requires:       libX11.so.6()(64bit), libX11-xcb.so.1()(64bit), libXcursor.so.1()(64bit), libXrandr.so.2()(64bit), libXi.so.6()(64bit)

%description
Mehrere Konten mit gemeinsamem Posteingang, Push per IMAP IDLE,
HTML-Mails originalgetreu (WebKitGTK) mit Schutz vor externen Inhalten,
Anhänge, Regeln mit automatischer Antwort und Farbschemata.

%install
cp -a %{stage}/usr %{buildroot}/

%files
/usr/bin/rivet
/usr/share/applications/rivet.desktop
/usr/share/icons/hicolor/*/apps/rivet.*
/usr/share/doc/rivet
/usr/share/licenses/rivet

# DocHound for Linux (tarball)

Install for your user (no root needed):

    ./install.sh

This copies `dochound-shim`, `dochound-daemon` and `dochound-setup` to
`~/.local/lib/dochound` (or `$DOCHOUND_PREFIX`), registers the native host
for Thunderbird, and installs an optional systemd user service. Then install
the DocHound add-on in Thunderbird: download `dochound-<version>.xpi` from the
same release and, in **Tools → Add-ons and Themes**, choose **Install Add-on
From File** from the gear menu.

- **deb, rpm or tarball Thunderbird** reads the registration in
  `~/.mozilla/native-messaging-hosts`.
- **Snap Thunderbird** (Ubuntu's default) reaches the host through the
  WebExtensions desktop portal, which reads the same registration. Thunderbird
  asks once whether it may start DocHound.
- **Flatpak Thunderbird** needs the portal switched on in its profile;
  `install.sh` does this for profiles that exist. If you start Flatpak
  Thunderbird for the first time later, run
  `~/.local/lib/dochound/dochound-setup flatpak-enable`. Where the portal is
  missing (Debian, for example), install `xdg-native-messaging-proxy` and run
  `dochound-setup flatpak-enable --proxy`.

Check what was found with `~/.local/lib/dochound/dochound-setup detect`.

Keep the daemon always running (optional):

    systemctl --user enable --now dochound.service

Uninstall with `~/.local/lib/dochound/uninstall.sh`. It leaves your Index in
`~/.local/share/dochound`.

DocHound needs `pdftotext` (poppler-utils), and `ocrmypdf` and `tesseract`
for scanned PDFs and images.

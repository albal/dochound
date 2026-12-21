#!/bin/sh
# Runs as root after the .deb or .rpm is installed or upgraded. The host
# manifest is already in place for every user; this only reports what was
# found, so nothing here may fail the install.
dochound-setup detect --system 2>/dev/null || true
cat <<'MSG'

DocHound is installed. Add the DocHound add-on in Thunderbird to start.
- Snap Thunderbird asks once whether it may start DocHound.
- Flatpak Thunderbird: each user runs 'dochound-setup flatpak-enable' once.
- Optional, keep the daemon running: systemctl --user enable --now dochound.service
MSG
exit 0

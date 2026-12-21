# DocHound for macOS

DocHound's programs are not signed by Apple yet, so macOS asks before it
runs the installer.

1. Install the tools DocHound reads attachments with, using
   [Homebrew](https://brew.sh):

       brew install poppler ocrmypdf tesseract ghostscript

2. Control-click **Install DocHound.command** and choose **Open**, then
   **Open** again. A Terminal window shows what it did. It copies
   `dochound-host`, `dochound-shim` and `dochound-daemon` to
   `~/.local/lib/dochound` and registers the native host for Thunderbird.
   No admin password is needed.

3. Install the DocHound add-on in Thunderbird and restart Thunderbird.

Your Index is kept in `~/Library/Application Support/dochound`.

Uninstall with `~/.local/lib/dochound/uninstall.sh`. It leaves your Index in
place.

From a terminal you can also run the installer directly:

    sh "/Volumes/DocHound <version>/Install DocHound.command"

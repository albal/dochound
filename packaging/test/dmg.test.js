// The macOS disk image: its folder is built from stand-in binaries (hdiutil
// runs only on macOS, in the release workflow), then installed and
// uninstalled for the current user by its own scripts.

import { test } from "node:test";
import assert from "node:assert/strict";

import { ADDON_ID, REPO, fs, mkfile, ok, path, readJson, run, sandbox } from "./helpers.js";

const MACOS = path.join(REPO, "packaging/macos");
const VERSION = /\[workspace\.package\][^[]*?version = "([^"]+)"/s.exec(
  fs.readFileSync(path.join(REPO, "Cargo.toml"), "utf8"),
)[1];

/** Builds the disk image's folder; the stand-in shim prints its PATH and arguments. */
function imageFolder(box) {
  const bins = path.join(box.dir, "release");
  mkfile(path.join(bins, "dochound-shim"), '#!/bin/sh\necho "PATH=$PATH"\necho "ARGS=$*"\n', 0o755);
  mkfile(path.join(bins, "dochound-daemon"), "#!/bin/sh\necho daemon\n", 0o755);
  const out = path.join(box.dir, "dist");
  ok(box, path.join(MACOS, "make-dmg.sh"), ["--bin-dir", bins, "--out", out, "--folder-only"]);
  const folder = path.join(out, `dochound-${VERSION}-macos`);
  assert.ok(fs.existsSync(path.join(folder, "Install DocHound.command")), `expected ${folder}`);
  return folder;
}

const libDir = (box) => path.join(box.home, ".local/lib/dochound");
const manifests = (box) => [
  path.join(box.home, "Library/Application Support/Mozilla/NativeMessagingHosts/dochound.json"),
  path.join(box.home, "Library/Mozilla/NativeMessagingHosts/dochound.json"),
];

test("the disk image holds the installer, the readme and the hidden payload", () => {
  const folder = imageFolder(sandbox());
  assert.deepEqual(fs.readdirSync(folder).sort(), [".dochound", "Install DocHound.command", "README.md"]);
  assert.deepEqual(fs.readdirSync(path.join(folder, ".dochound")).sort(), [
    "dochound-daemon", "dochound-host", "dochound-shim", "uninstall.sh",
  ]);
});

test("Install DocHound.command installs for the current user and registers the host", () => {
  const box = sandbox();
  const folder = imageFolder(box);

  ok(box, path.join(folder, "Install DocHound.command"));

  for (const exe of ["dochound-host", "dochound-shim", "dochound-daemon", "uninstall.sh"]) {
    assert.ok(fs.statSync(path.join(libDir(box), exe)).mode & 0o100, `${exe} is executable`);
  }
  for (const file of manifests(box)) {
    const manifest = readJson(file);
    assert.equal(manifest.name, "dochound");
    assert.equal(manifest.path, path.join(libDir(box), "dochound-host"));
    assert.deepEqual(manifest.allowed_extensions, [ADDON_ID]);
  }
});

test("dochound-host adds the Homebrew folders after Thunderbird's PATH and passes its arguments on", () => {
  const box = sandbox();
  ok(box, path.join(imageFolder(box), "Install DocHound.command"));

  const r = run(box, path.join(libDir(box), "dochound-host"), ["/path/to/dochound.json", ADDON_ID], {
    PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
  });

  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /^PATH=\/usr\/bin:\/bin:\/usr\/sbin:\/sbin:\/opt\/homebrew\/bin:\/usr\/local\/bin:\/opt\/local\/bin$/m);
  assert.match(r.stdout, new RegExp(`^ARGS=/path/to/dochound.json ${ADDON_ID}$`, "m"));
});

test("uninstall.sh removes the program and registration but leaves the Index", () => {
  const box = sandbox();
  ok(box, path.join(imageFolder(box), "Install DocHound.command"));
  const index = path.join(box.home, "Library/Application Support/dochound/index.sqlite3");
  mkfile(index, "my index");

  ok(box, path.join(libDir(box), "uninstall.sh"));

  assert.equal(fs.existsSync(libDir(box)), false);
  for (const file of manifests(box)) assert.equal(fs.existsSync(file), false, file);
  assert.equal(fs.readFileSync(index, "utf8"), "my index");
});

test("uninstall.sh leaves a registration of another shim alone", () => {
  const box = sandbox();
  ok(box, path.join(imageFolder(box), "Install DocHound.command"));
  const [mine, other] = manifests(box);
  const dev = JSON.stringify({ name: "dochound", path: "/Users/me/src/dochound/target/debug/dochound-shim" });
  fs.writeFileSync(other, dev);

  ok(box, path.join(libDir(box), "uninstall.sh"));

  assert.equal(fs.existsSync(mine), false);
  assert.equal(fs.readFileSync(other, "utf8"), dev);
});

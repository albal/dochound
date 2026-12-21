// The tarball: built from release binaries, installed and uninstalled for
// the current user by its own scripts.

import { test } from "node:test";
import assert from "node:assert/strict";

import {
  ADDON_ID, LINUX, execFileSync, fakeTool, fs, mkfile, ok, path, readJson, sandbox, toolLog,
} from "./helpers.js";

const VERSION = /\[workspace\.package\][^[]*?version = "([^"]+)"/s.exec(
  fs.readFileSync(path.join(LINUX, "../../Cargo.toml"), "utf8"),
)[1];

/** Builds the tarball from stand-in binaries and unpacks it; returns the unpacked folder. */
function unpackedTarball(box) {
  const bins = path.join(box.dir, "release");
  mkfile(path.join(bins, "dochound-shim"), "#!/bin/sh\necho shim\n", 0o755);
  mkfile(path.join(bins, "dochound-daemon"), "#!/bin/sh\necho daemon\n", 0o755);
  const out = path.join(box.dir, "dist");
  ok(box, path.join(LINUX, "make-tarball.sh"), ["--bin-dir", bins, "--arch", "x86_64", "--out", out]);
  const name = `dochound-${VERSION}-linux-x86_64`;
  const tarball = path.join(out, `${name}.tar.gz`);
  assert.ok(fs.existsSync(tarball), `expected ${tarball}`);
  const unpack = path.join(box.dir, "unpack");
  fs.mkdirSync(unpack);
  execFileSync("tar", ["-xzf", tarball, "-C", unpack]);
  return path.join(unpack, name);
}

const libDir = (box) => path.join(box.home, ".local/lib/dochound");
const unitFile = (box) => path.join(box.home, ".config/systemd/user/dochound.service");
const manifests = (box) => [
  path.join(box.home, ".mozilla/native-messaging-hosts/dochound.json"),
  path.join(box.home, ".config/mozilla/native-messaging-hosts/dochound.json"),
];

test("install.sh installs for the current user and registers the host", () => {
  const box = sandbox();
  fakeTool(box, "systemctl");
  const dir = unpackedTarball(box);

  const { stdout } = ok(box, path.join(dir, "install.sh"));

  for (const exe of ["dochound-shim", "dochound-daemon", "dochound-setup", "uninstall.sh"]) {
    const file = path.join(libDir(box), exe);
    assert.ok(fs.statSync(file).mode & 0o100, `${exe} is executable`);
  }
  for (const file of manifests(box)) {
    const manifest = readJson(file);
    assert.equal(manifest.path, path.join(libDir(box), "dochound-shim"));
    assert.deepEqual(manifest.allowed_extensions, [ADDON_ID]);
  }
  const unit = fs.readFileSync(unitFile(box), "utf8");
  assert.match(unit, /^ExecStart="(.*)" --no-idle-exit$/m);
  assert.equal(/^ExecStart="(.*)" --no-idle-exit$/m.exec(unit)[1], path.join(libDir(box), "dochound-daemon"));
  // The service is optional: installed, but not switched on.
  assert.match(toolLog(box), /^systemctl --user daemon-reload$/m);
  assert.doesNotMatch(toolLog(box), /enable/);
  assert.match(stdout, /systemctl --user enable --now dochound\.service/);
});

test("install.sh sets up a Flatpak Thunderbird it finds", () => {
  const box = sandbox();
  fakeTool(box, "gdbus", "echo 'interface org.freedesktop.portal.WebExtensions {'");
  fs.mkdirSync(path.join(box.root, "var/lib/flatpak/app/org.mozilla.thunderbird"), { recursive: true });
  const profile = path.join(box.home, ".var/app/org.mozilla.thunderbird/.thunderbird/x.default");
  mkfile(path.join(profile, "prefs.js"));
  const dir = unpackedTarball(box);

  const { stdout } = ok(box, path.join(dir, "install.sh"));

  assert.match(fs.readFileSync(path.join(profile, "user.js"), "utf8"), /native-messaging", 2\);/);
  assert.match(stdout, /Thunderbird Flatpak \(org\.mozilla\.thunderbird\): ready/);
});

test("uninstall.sh removes the program and registration but leaves the Index", () => {
  const box = sandbox();
  fakeTool(box, "systemctl");
  const dir = unpackedTarball(box);
  ok(box, path.join(dir, "install.sh"));
  const index = path.join(box.home, ".local/share/dochound/index.sqlite3");
  mkfile(index, "my index");

  ok(box, path.join(libDir(box), "uninstall.sh"));

  assert.equal(fs.existsSync(libDir(box)), false);
  assert.equal(fs.existsSync(unitFile(box)), false);
  for (const file of manifests(box)) assert.equal(fs.existsSync(file), false, file);
  assert.equal(fs.readFileSync(index, "utf8"), "my index");
  assert.match(toolLog(box), /^systemctl --user disable --now dochound\.service$/m);
});

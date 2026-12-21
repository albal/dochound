// The .deb and .rpm: their contents are declared in nfpm.yaml. nFPM itself
// is not run here; these check that the pieces agree with each other.

import { test } from "node:test";
import assert from "node:assert/strict";

import { ADDON_ID, LINUX, SETUP, fs, ok, path, sandbox } from "./helpers.js";

const nfpm = fs.readFileSync(path.join(LINUX, "nfpm.yaml"), "utf8");
const SHIM = "/usr/lib/dochound/dochound-shim";

/** The `contents` entries as {src, dst, packager} (the file is simple enough to read line by line). */
function contents() {
  const entries = [];
  for (const line of nfpm.split("\n")) {
    const m = /^\s+(-\s+)?(src|dst|packager|type): (.+)$/.exec(line);
    if (!m) continue;
    if (m[1]) entries.push({});
    entries.at(-1)[m[2]] = m[3].trim();
  }
  return entries;
}

test("the packages install the shim and daemon side by side, where the manifest points", () => {
  const dsts = contents().map((e) => e.dst);
  assert.ok(dsts.includes(SHIM));
  // The shim starts dochound-daemon from its own folder.
  assert.ok(dsts.includes(path.join(path.dirname(SHIM), "dochound-daemon")));
  const unit = fs.readFileSync(path.join(LINUX, "dochound.service"), "utf8");
  assert.match(unit, /^ExecStart=\/usr\/lib\/dochound\/dochound-daemon --no-idle-exit$/m);

  const box = sandbox();
  const manifest = JSON.parse(ok(box, SETUP, ["manifest", SHIM]).stdout);
  assert.equal(manifest.path, SHIM);
  assert.deepEqual(manifest.allowed_extensions, [ADDON_ID]);
});

test("the .deb registers in /usr/lib/mozilla and the .rpm in both lib and lib64", () => {
  const manifests = contents().filter((e) => e.dst?.endsWith("/native-messaging-hosts/dochound.json"));
  const forPackager = (p) => manifests.filter((e) => !e.packager || e.packager === p).map((e) => e.dst).sort();
  assert.deepEqual(forPackager("deb"), ["/usr/lib/mozilla/native-messaging-hosts/dochound.json"]);
  assert.deepEqual(forPackager("rpm"), [
    "/usr/lib/mozilla/native-messaging-hosts/dochound.json",
    "/usr/lib64/mozilla/native-messaging-hosts/dochound.json",
  ]);
  for (const m of manifests) assert.equal(m.src, "target/packaging/dochound.json");
});

test("the files nfpm.yaml packages from the repository exist", () => {
  const repo = path.resolve(LINUX, "../..");
  for (const { src } of contents()) {
    if (src?.startsWith("packaging/")) assert.ok(fs.existsSync(path.join(repo, src)), src);
  }
  assert.ok(fs.existsSync(path.join(repo, /postinstall: (\S+)/.exec(nfpm)[1])));
});

test("the .deb puts the add-on, named by its ID, in Thunderbird's extensions folder", () => {
  const addon = contents().filter((e) => e.dst?.includes("/extensions/"));
  assert.deepEqual(addon, [
    {
      src: `target/packaging/${ADDON_ID}.xpi`,
      dst: `/usr/lib/thunderbird/extensions/${ADDON_ID}.xpi`,
      packager: "deb",
    },
  ]);
  // build-packages.sh makes that file from the add-on before nFPM runs.
  const build = fs.readFileSync(path.join(LINUX, "build-packages.sh"), "utf8");
  assert.ok(build.includes(`mv "$XPI" target/packaging/${ADDON_ID}.xpi`));
  assert.ok(build.indexOf("make-xpi.sh") < build.indexOf("nfpm package"));
});

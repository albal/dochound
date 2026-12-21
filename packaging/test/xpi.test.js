// The Thunderbird add-on file: a zip of addon/ without its tests.

import { test } from "node:test";
import assert from "node:assert/strict";

import { REPO, execFileSync, fs, path, run, sandbox } from "./helpers.js";

const MAKE_XPI = path.join(REPO, "packaging/addon/make-xpi.sh");
const VERSION = /\[workspace\.package\][^[]*?version = "([^"]+)"/s.exec(
  fs.readFileSync(path.join(REPO, "Cargo.toml"), "utf8"),
)[1];

/** The files the add-on is made of, relative to addon/, without its tests. */
function addonFiles(dir = path.join(REPO, "addon"), prefix = "") {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const rel = prefix + e.name;
    if (e.isDirectory()) return rel === "test" ? [] : addonFiles(path.join(dir, e.name), `${rel}/`);
    return [rel];
  });
}

test("the add-on's version is the workspace version", () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(REPO, "addon/manifest.json"), "utf8"));
  assert.equal(manifest.version, VERSION);
});

test("make-xpi.sh zips the add-on with manifest.json at the root and no tests", () => {
  const box = sandbox();
  const out = path.join(box.dir, "dist");

  const r = run(box, MAKE_XPI, ["--out", out]);

  assert.equal(r.status, 0, r.stderr);
  const xpi = path.join(out, `dochound-${VERSION}.xpi`);
  assert.equal(r.stdout.trim(), xpi);
  const listed = execFileSync("unzip", ["-Z1", xpi], { encoding: "utf8" }).trim().split("\n");
  assert.deepEqual([...listed].sort(), addonFiles().sort());
  assert.ok(listed.includes("manifest.json"));
  assert.ok(!listed.some((f) => f.startsWith("test/")));
});

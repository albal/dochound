// Runs the Linux packaging scripts against a throwaway HOME and a fake
// system root, so nothing on the machine running the tests is touched.

import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
export const LINUX = path.join(REPO, "packaging/linux");
export const SETUP = path.join(LINUX, "dochound-setup");
/** The shell the scripts run under; set DOCHOUND_TEST_SHELL=dash to check POSIX sh. */
const SHELL = process.env.DOCHOUND_TEST_SHELL || "sh";
export const ADDON_ID = JSON.parse(
  fs.readFileSync(path.join(REPO, "addon/manifest.json"), "utf8"),
).browser_specific_settings.gecko.id;

/** A fresh sandbox: `home`, `root` (stands in for `/`), and `bin` for fake tools.
 *  Its path has a space in it, as a user's home folder may. */
export function sandbox() {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "dochound pkg-")));
  const box = {
    dir,
    home: path.join(dir, "home"),
    root: path.join(dir, "root"),
    bin: path.join(dir, "bin"),
    log: path.join(dir, "tools.log"),
  };
  for (const d of [box.home, box.root, box.bin]) fs.mkdirSync(d, { recursive: true });
  return box;
}

/** Puts an executable fake `name` on the sandbox PATH; it logs its argv and runs `body`. */
export function fakeTool(box, name, body = "") {
  const file = path.join(box.bin, name);
  fs.writeFileSync(file, `#!/bin/sh\necho "${name} $*" >> '${box.log}'\n${body}\n`);
  fs.chmodSync(file, 0o755);
}

export function toolLog(box) {
  return fs.existsSync(box.log) ? fs.readFileSync(box.log, "utf8") : "";
}

/** Runs a script with `sh` in the sandbox; returns { status, stdout, stderr }. */
export function run(box, script, args = [], extraEnv = {}) {
  const env = {
    HOME: box.home,
    PATH: `${box.bin}:/usr/bin:/bin`,
    DOCHOUND_SYSROOT: box.root,
    LANG: "C",
    ...extraEnv,
  };
  const r = spawnSync(SHELL, [script, ...args], { env, encoding: "utf8" });
  return { status: r.status, stdout: r.stdout, stderr: r.stderr };
}

/** Like `run`, but fails the test with the script's output if it fails. */
export function ok(box, script, args = [], extraEnv = {}) {
  const r = run(box, script, args, extraEnv);
  if (r.status !== 0) {
    throw new Error(`${path.basename(script)} ${args.join(" ")} exited ${r.status}\n${r.stdout}\n${r.stderr}`);
  }
  return r;
}

export function mkfile(file, content = "", mode = 0o644) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, content);
  fs.chmodSync(file, mode);
}

export function readJson(file) {
  return JSON.parse(fs.readFileSync(file, "utf8"));
}

export { execFileSync, fs, path };

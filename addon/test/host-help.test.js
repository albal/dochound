// Help for a missing or broken native host: telling the two apart, and the
// release downloads that install the host on each system.

import { test } from "node:test";
import assert from "node:assert/strict";

import { connectDaemon, DaemonError } from "../core/daemon-client.js";
import { BREW_TOOLS, hostProblem, hostProblemLabel, setupHelp } from "../core/host-help.js";
import { fakeNativePort } from "./fakes.js";

const DOWNLOAD = "https://github.com/albal/dochound/releases/download/v0.1.2/";

test("a host Thunderbird cannot find is missing", async () => {
  const port = fakeNativePort();
  const daemon = connectDaemon(port);
  const pending = daemon.request({ op: "status" });
  port.crash("No such native application dochound");
  const error = await pending.catch((e) => e);
  assert.deepEqual(hostProblem(error), { missing: true, message: "No such native application dochound" });
  assert.match(hostProblemLabel(hostProblem(error)), /isn't installed/);
});

test("a host that is registered but fails is broken, not missing", () => {
  const problem = hostProblem(new DaemonError("unavailable", "An unexpected error occurred"));
  assert.deepEqual(problem, { missing: false, message: "An unexpected error occurred" });
  assert.equal(
    hostProblemLabel(problem),
    "The DocHound native host is installed but isn't working: An unexpected error occurred",
  );
});

test("errors the daemon answers with are not host problems", () => {
  assert.equal(hostProblem(new DaemonError("bad_request", "unknown op")), null);
  assert.equal(hostProblem(new Error("boom")), null);
  assert.equal(hostProblem(null), null);
  assert.equal(hostProblemLabel(null), "");
});

test("on 64-bit Intel Linux the steps offer this version's .deb, .rpm and tarball", () => {
  const help = setupHelp({ os: "linux", arch: "x86-64" }, "0.1.2");
  assert.equal(help.supported, true);
  assert.equal(help.page, "https://github.com/albal/dochound/releases/tag/v0.1.2");
  const [deb, rpm, tarball, restart] = help.steps;
  assert.equal(deb.url, `${DOWNLOAD}dochound_0.1.2-1_amd64.deb`);
  assert.equal(deb.command, "sudo apt install ./dochound_0.1.2-1_amd64.deb");
  assert.equal(rpm.url, `${DOWNLOAD}dochound-0.1.2-1.x86_64.rpm`);
  assert.equal(rpm.command, "sudo dnf install ./dochound-0.1.2-1.x86_64.rpm");
  assert.equal(tarball.url, `${DOWNLOAD}dochound-0.1.2-linux-x86_64.tar.gz`);
  assert.match(tarball.command, /poppler-utils ocrmypdf tesseract/);
  assert.equal(restart.label, "Restart Thunderbird");
});

test("on ARM Linux the steps offer the arm64 packages", () => {
  for (const arch of ["aarch64", "arm64"]) {
    const [deb, rpm, tarball] = setupHelp({ os: "linux", arch }, "0.1.2").steps;
    assert.equal(deb.file, "dochound_0.1.2-1_arm64.deb");
    assert.equal(rpm.file, "dochound-0.1.2-1.aarch64.rpm");
    assert.equal(tarball.file, "dochound-0.1.2-linux-aarch64.tar.gz");
  }
});

test("on a Mac the steps install the tools with Homebrew, then the universal disk image", () => {
  for (const arch of ["aarch64", "x86-64"]) {
    const help = setupHelp({ os: "mac", arch }, "0.1.2");
    const [tools, dmg] = help.steps;
    assert.equal(tools.command, BREW_TOOLS);
    assert.equal(dmg.url, `${DOWNLOAD}dochound-0.1.2-macos-universal.dmg`);
  }
});

test("Windows and unknown processors get a reason instead of steps", () => {
  assert.deepEqual(setupHelp({ os: "win", arch: "x86-64" }, "0.1.2"), {
    supported: false,
    page: "https://github.com/albal/dochound/releases/tag/v0.1.2",
    reason: "DocHound doesn't run on Windows yet.",
  });
  const help = setupHelp({ os: "linux", arch: "x86-32" }, "0.1.2");
  assert.equal(help.supported, false);
  assert.match(help.reason, /x86-32/);
});

test("the download names match what the release workflow builds", async () => {
  // packaging/linux/build-packages.sh and make-tarball.sh name the files.
  const { readFile } = await import("node:fs/promises");
  const tarball = await readFile(new URL("../../packaging/linux/make-tarball.sh", import.meta.url), "utf8");
  assert.match(tarball, /NAME=dochound-\$VERSION-linux-\$ARCH/);
  const dmg = await readFile(new URL("../../packaging/macos/make-dmg.sh", import.meta.url), "utf8");
  assert.match(dmg, /macos-universal\.dmg/);
});

// dochound-setup: the native host manifest, finding Thunderbird, and
// registering the host for each Thunderbird packaging.

import { test } from "node:test";
import assert from "node:assert/strict";

import { ADDON_ID, SETUP, fakeTool, fs, mkfile, ok, path, readJson, sandbox, toolLog } from "./helpers.js";

test("the host manifest names the shim and allows only the DocHound add-on", () => {
  const box = sandbox();
  const { stdout } = ok(box, SETUP, ["manifest", "/usr/lib/dochound/dochound-shim"]);
  assert.deepEqual(JSON.parse(stdout), {
    name: "dochound",
    description: "DocHound native host",
    path: "/usr/lib/dochound/dochound-shim",
    type: "stdio",
    allowed_extensions: [ADDON_ID],
  });
});

// Thunderbird reads ~/.mozilla today; Gecko is moving to $XDG_CONFIG_HOME/mozilla,
// and the portal and the proxy read both.
const userManifests = (box) => [
  path.join(box.home, ".mozilla/native-messaging-hosts/dochound.json"),
  path.join(box.home, ".config/mozilla/native-messaging-hosts/dochound.json"),
];

test("a user registration is read by a deb, rpm or tarball Thunderbird and by the portal", () => {
  const box = sandbox();
  const shim = path.join(box.home, ".local/lib/dochound/dochound-shim");
  ok(box, SETUP, ["install-user-manifest", shim]);
  for (const file of userManifests(box)) {
    assert.equal(readJson(file).path, shim, file);
    assert.deepEqual(readJson(file).allowed_extensions, [ADDON_ID]);
  }
});

test("removing a user registration leaves one that points at another shim", () => {
  const box = sandbox();
  const shim = path.join(box.home, ".local/lib/dochound/dochound-shim");
  ok(box, SETUP, ["install-user-manifest", shim]);
  const [legacy, xdg] = userManifests(box);
  const devBuild = JSON.stringify({ name: "dochound", path: "/src/dochound/target/debug/dochound-shim" });
  mkfile(xdg, devBuild);

  ok(box, SETUP, ["remove-user-manifest", shim]);

  assert.equal(fs.existsSync(legacy), false);
  assert.equal(fs.readFileSync(xdg, "utf8"), devBuild);
});

// What `gdbus introspect` prints for the portal object when the
// WebExtensions portal is there (abridged).
const PORTAL_WITH_WEBEXTENSIONS = `node /org/freedesktop/portal/desktop {
  interface org.freedesktop.portal.FileChooser {
  };
  interface org.freedesktop.portal.WebExtensions {
  };
};`;
const PORTAL_WITHOUT_WEBEXTENSIONS = `node /org/freedesktop/portal/desktop {
  interface org.freedesktop.portal.FileChooser {
  };
};`;

function withPortal(box, introspection) {
  fakeTool(box, "gdbus", `cat <<'OUT'\n${introspection}\nOUT`);
}

const installSnap = (box) => fs.mkdirSync(path.join(box.root, "snap/thunderbird/current"), { recursive: true });
const installFlatpak = (box, id = "org.mozilla.thunderbird") =>
  fs.mkdirSync(path.join(box.root, "var/lib/flatpak/app", id), { recursive: true });
const flatpakProfile = (box, id = "org.mozilla.thunderbird", name = "abcd.default-release") => {
  const dir = path.join(box.home, ".var/app", id, ".thunderbird", name);
  mkfile(path.join(dir, "prefs.js"), "// prefs\n");
  return dir;
};

test("detect reports each Thunderbird packaging it finds", () => {
  const box = sandbox();
  withPortal(box, PORTAL_WITH_WEBEXTENSIONS);
  mkfile(path.join(box.root, "usr/lib/thunderbird/thunderbird"), "", 0o755);
  installSnap(box);
  installFlatpak(box);
  ok(box, SETUP, ["install-user-manifest", "/opt/dochound/dochound-shim"]);

  const { stdout } = ok(box, SETUP, ["detect"]);
  assert.match(stdout, /Thunderbird \(deb, rpm or tarball\) in \/usr\/lib\/thunderbird: ready/);
  assert.match(stdout, /Thunderbird Snap: ready/);
  assert.match(stdout, /Thunderbird Flatpak \(org\.mozilla\.thunderbird\):/);
});

test("detect says when a Thunderbird is found but the host is not registered", () => {
  const box = sandbox();
  mkfile(path.join(box.root, "opt/thunderbird/thunderbird"), "", 0o755);
  const { stdout } = ok(box, SETUP, ["detect"]);
  assert.match(stdout, /in \/opt\/thunderbird: not ready.*not registered/);
});

test("detect says when nothing is installed", () => {
  const box = sandbox();
  const { stdout } = ok(box, SETUP, ["detect"]);
  assert.match(stdout, /No Thunderbird found/);
});

test("a Snap Thunderbird without the WebExtensions portal is reported as not ready", () => {
  const box = sandbox();
  withPortal(box, PORTAL_WITHOUT_WEBEXTENSIONS);
  installSnap(box);
  ok(box, SETUP, ["install-user-manifest", "/opt/dochound/dochound-shim"]);
  const { stdout } = ok(box, SETUP, ["detect"]);
  assert.match(stdout, /Thunderbird Snap: not ready/);
  assert.match(stdout, /WebExtensions portal/);
});

test("flatpak-enable turns on the portal in each Flatpak profile, once", () => {
  const box = sandbox();
  withPortal(box, PORTAL_WITH_WEBEXTENSIONS);
  installFlatpak(box);
  const profiles = [flatpakProfile(box), flatpakProfile(box, "org.mozilla.thunderbird", "efgh.work")];
  mkfile(path.join(profiles[1], "user.js"), 'user_pref("mail.mine", true);\n');
  // As the .deb and .rpm install it.
  mkfile(path.join(box.root, "usr/lib/mozilla/native-messaging-hosts/dochound.json"), "{}");

  ok(box, SETUP, ["flatpak-enable"]);
  ok(box, SETUP, ["flatpak-enable"]);

  for (const dir of profiles) {
    const userJs = fs.readFileSync(path.join(dir, "user.js"), "utf8");
    const lines = userJs.split("\n").filter((l) => l.includes("widget.use-xdg-desktop-portal"));
    assert.deepEqual(lines, ['user_pref("widget.use-xdg-desktop-portal.native-messaging", 2);']);
  }
  assert.match(fs.readFileSync(path.join(profiles[1], "user.js"), "utf8"), /mail\.mine/);
  assert.match(ok(box, SETUP, ["detect"]).stdout, /Thunderbird Flatpak \(org\.mozilla\.thunderbird\): ready/);
});

test("flatpak-disable takes out only what flatpak-enable added", () => {
  const box = sandbox();
  withPortal(box, PORTAL_WITH_WEBEXTENSIONS);
  installFlatpak(box);
  const dir = flatpakProfile(box);
  mkfile(path.join(dir, "user.js"), 'user_pref("mail.mine", true);\n');

  ok(box, SETUP, ["flatpak-enable"]);
  ok(box, SETUP, ["flatpak-disable"]);

  assert.equal(fs.readFileSync(path.join(dir, "user.js"), "utf8"), 'user_pref("mail.mine", true);\n');
});

test("a Flatpak Thunderbird that has never been started is told to start once", () => {
  const box = sandbox();
  withPortal(box, PORTAL_WITH_WEBEXTENSIONS);
  installFlatpak(box);
  const { stdout } = ok(box, SETUP, ["flatpak-enable"]);
  assert.match(stdout, /start .*Thunderbird once/i);
  assert.match(ok(box, SETUP, ["detect"]).stdout, /Flatpak \(org\.mozilla\.thunderbird\): not ready/);
});

test("without the portal, Flatpak uses xdg-native-messaging-proxy only when asked", () => {
  const box = sandbox();
  withPortal(box, PORTAL_WITHOUT_WEBEXTENSIONS);
  fakeTool(box, "flatpak");
  mkfile(path.join(box.root, "usr/share/dbus-1/services/org.freedesktop.NativeMessagingProxy.service"));
  const id = "org.mozilla.thunderbird";
  fs.mkdirSync(path.join(box.home, ".local/share/flatpak/app", id), { recursive: true });
  const dir = flatpakProfile(box);

  const plain = ok(box, SETUP, ["flatpak-enable"]);
  assert.match(plain.stdout, /flatpak-enable --proxy/);
  assert.equal(fs.existsSync(path.join(dir, "user.js")), false);
  assert.doesNotMatch(toolLog(box), /^flatpak /m);

  ok(box, SETUP, ["flatpak-enable", "--proxy"]);
  assert.match(fs.readFileSync(path.join(dir, "user.js"), "utf8"),
    /user_pref\("widget\.use-xdg-desktop-portal\.native-messaging-proxy", 2\);/);
  assert.match(toolLog(box), new RegExp(`flatpak override --user --talk-name=org.freedesktop.NativeMessagingProxy ${id}`));
});

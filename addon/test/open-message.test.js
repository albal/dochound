// Seam 2: Open Message, driven through a fake Thunderbird profile and a fake
// native port.

import { test } from "node:test";
import assert from "node:assert/strict";

import { createMessageOpener } from "../core/open-message.js";
import { messageIdOf } from "../core/message-id.js";
import { connectDaemon } from "../core/daemon-client.js";
import { fakeMailProfile, fakeNativePort } from "./fakes.js";

const GMAIL = { id: "account1", name: "Gmail", type: "imap", identities: [{ email: "al@gmail.example" }] };
const ACCOUNT = { key: "al@gmail.example/imap", id_hint: "account1" };

const PCN = {
  headerMessageId: "pcn-4711@council.example",
  author: "Council <noreply@council.example>",
  subject: "Your penalty charge notice",
  date: new Date("2025-04-18T10:00:00Z"),
  size: 48213,
};

/** A message with no Message-ID header, as Thunderbird presents it. */
const SCAN = {
  headerMessageId: "md5:1B2M2Y8AsgTpgAmY7PhCfg==",
  author: "Scanner <scanner@office.example>",
  subject: "Scanned document",
  date: new Date("2025-03-02T08:15:00Z"),
  size: 90210,
};

/** The Sighting summary a search result carries for `message`. */
async function sightingOf(message, folders, account = ACCOUNT) {
  const { message_id, synthetic } = await messageIdOf(message);
  return {
    account,
    message_id,
    synthetic,
    subject: message.subject,
    author: message.author,
    date: message.date.getTime(),
    folders,
  };
}

function setup(accounts, { port = fakeNativePort() } = {}) {
  const profile = fakeMailProfile(accounts);
  const opener = createMessageOpener({
    accounts: profile.accounts,
    folders: profile.folders,
    messages: profile.messages,
    messageDisplay: profile.messageDisplay,
    daemon: connectDaemon(port),
  });
  return { opener, profile, port };
}

const removals = (port) =>
  port.sent.filter((m) => m.op === "remove_location").map(({ id, ...m }) => m);

test("Open Message opens the message from its Location", async () => {
  const { opener, profile, port } = setup([{ ...GMAIL, folders: [{ path: "/INBOX", messages: [PCN] }] }]);

  const outcome = await opener.open(await sightingOf(PCN, ["/INBOX"]));

  assert.deepEqual(outcome, { opened: true, folder: "/INBOX", removed: [] });
  assert.equal(profile.opened.length, 1);
  assert.equal(profile.opened[0].headerMessageId, PCN.headerMessageId);
  assert.deepEqual(removals(port), []);
});

test("a Gmail message archived out of the Inbox opens through a label folder that still holds it", async () => {
  const { opener, profile, port } = setup([
    {
      ...GMAIL,
      folders: [
        { path: "/INBOX", messages: [] },
        { path: "/Receipts", messages: [PCN] },
        { path: "/[Gmail]/All Mail", messages: [PCN] },
      ],
    },
  ]);

  const outcome = await opener.open(await sightingOf(PCN, ["/INBOX", "/Receipts", "/[Gmail]/All Mail"]));

  assert.deepEqual(outcome, { opened: true, folder: "/Receipts", removed: ["/INBOX"] });
  assert.equal(profile.opened[0].folder.path, "/Receipts");
  assert.deepEqual(removals(port), [
    { op: "remove_location", account: ACCOUNT, message_id: PCN.headerMessageId, folder: "/INBOX" },
  ]);
});

test("a Location whose folder no longer exists is removed", async () => {
  const { opener, port } = setup([
    { ...GMAIL, folders: [{ path: "/Receipts/2025", messages: [PCN] }] },
  ]);

  // "/Receipts" is gone; Thunderbird's loose path match would still return "/Receipts/2025".
  const outcome = await opener.open(await sightingOf(PCN, ["/Receipts", "/Receipts/2025"]));

  assert.deepEqual(outcome, { opened: true, folder: "/Receipts/2025", removed: ["/Receipts"] });
  assert.deepEqual(removals(port).map((m) => m.folder), ["/Receipts"]);
});

test("a message with a Synthetic Message-ID is found by a header search and opened", async () => {
  const sameSenderSameMinute = { ...SCAN, headerMessageId: "md5:other==", subject: "Another scan", size: 1234 };
  // Thunderbird made up a different md5 for the stored copy: it must not matter.
  const stored = { ...SCAN, headerMessageId: "md5:RewrittenStatusHeaders==" };
  const { opener, profile, port } = setup([
    { ...GMAIL, folders: [{ path: "/Scans", messages: [sameSenderSameMinute, sameSenderSameMinute, stored] }] },
  ]);
  const sighting = await sightingOf(SCAN, ["/Scans"]);
  assert.equal(sighting.synthetic, true);

  const outcome = await opener.open(sighting);

  assert.deepEqual(outcome, { opened: true, folder: "/Scans", removed: [] });
  assert.equal(profile.opened[0].subject, "Scanned document");
  assert.equal(profile.opened[0].size, SCAN.size);
  assert.ok(
    profile.queries.every((q) => q.headerMessageId === undefined),
    "a Synthetic Message-ID is never something Thunderbird can look up",
  );
  assert.deepEqual(removals(port), []);
});

test("a message gone from all its Locations is found by a header search of its Account", async () => {
  const { opener, profile, port } = setup([
    {
      ...GMAIL,
      folders: [
        { path: "/Scans", messages: [] },
        { path: "/Archive/2025", messages: [SCAN] },
      ],
    },
  ]);

  const outcome = await opener.open(await sightingOf(SCAN, ["/Scans"]));

  assert.deepEqual(outcome, { opened: true, folder: "/Archive/2025", removed: ["/Scans"] });
  assert.equal(profile.opened[0].folder.path, "/Archive/2025");
  assert.deepEqual(removals(port).map((m) => m.folder), ["/Scans"]);
});

test("a message with its own Message-ID that moved is found by Message-ID in its Account", async () => {
  const { opener, profile } = setup([
    {
      ...GMAIL,
      folders: [
        { path: "/INBOX", messages: [] },
        { path: "/Old", messages: [PCN] },
      ],
    },
  ]);

  const outcome = await opener.open(await sightingOf(PCN, ["/INBOX"]));

  assert.deepEqual(outcome, { opened: true, folder: "/Old", removed: ["/INBOX"] });
  assert.equal(profile.opened[0].headerMessageId, PCN.headerMessageId);
});

test("a message that has gone everywhere is not opened, and all its Locations are removed", async () => {
  const { opener, profile, port } = setup([
    { ...GMAIL, folders: [{ path: "/INBOX", messages: [] }, { path: "/Receipts", messages: [] }] },
  ]);

  const outcome = await opener.open(await sightingOf(PCN, ["/INBOX", "/Receipts"]));

  assert.deepEqual(outcome, { opened: false, folder: null, removed: ["/INBOX", "/Receipts"] });
  assert.equal(profile.opened.length, 0);
  assert.deepEqual(removals(port).map((m) => m.folder), ["/INBOX", "/Receipts"]);
});

test("the Account is found by its key, as its Thunderbird id differs between profiles", async () => {
  const { opener, profile } = setup([
    { id: "account1", name: "Other", type: "pop3", identities: [{ email: "someone@else.example" }], folders: [{ path: "/INBOX", messages: [] }] },
    { ...GMAIL, id: "account7", folders: [{ path: "/INBOX", messages: [PCN] }] },
  ]);

  const outcome = await opener.open(await sightingOf(PCN, ["/INBOX"]));

  assert.equal(outcome.opened, true);
  assert.equal(profile.opened[0].folder.accountId, "account7");
});

test("nothing is removed for an Account this Thunderbird profile doesn't have", async () => {
  const { opener, port } = setup([
    { id: "account1", name: "Other", type: "pop3", identities: [{ email: "someone@else.example" }], folders: [{ path: "/INBOX", messages: [] }] },
  ]);

  const outcome = await opener.open(await sightingOf(PCN, ["/INBOX"]));

  assert.deepEqual(outcome, { opened: false, folder: null, removed: [] });
  assert.deepEqual(removals(port), []);
});

test("a Location is kept when Thunderbird fails to search it", async () => {
  const { opener, profile, port } = setup([
    { ...GMAIL, folders: [{ path: "/INBOX", messages: [] }, { path: "/Receipts", messages: [PCN] }] },
  ]);
  const query = profile.messages.query;
  profile.messages.query = async (q) => {
    if (q.folderId === "account1://INBOX") throw new Error("folder is being compacted");
    return query(q);
  };

  const outcome = await opener.open(await sightingOf(PCN, ["/INBOX", "/Receipts"]));

  assert.deepEqual(outcome, { opened: true, folder: "/Receipts", removed: [] });
  assert.deepEqual(removals(port), []);
});

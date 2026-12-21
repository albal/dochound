// Seam 2, clean-up: deleted and moved messages, and a Re-index that
// reconciles the folder and checks Skipped Sightings again under the
// current settings.

import { test } from "node:test";
import assert from "node:assert/strict";

import { createIndexer, RECONCILE_BATCH_BYTES } from "../core/indexer.js";
import { connectDaemon } from "../core/daemon-client.js";
import { syntheticMessageId } from "../core/message-id.js";
import { fakeAccountsApi, fakeMessagesApi, fakeNativePort } from "./fakes.js";

const WORK = { id: "account1", name: "Work", type: "imap", identities: [{ email: "al@example.com" }] };
const HOME = { id: "account2", name: "Home", type: "pop3", identities: [{ email: "me@home.example" }] };
const WORK_KEY = { key: "al@example.com/imap", id_hint: "account1" };
const HOME_KEY = { key: "me@home.example/pop3", id_hint: "account2" };

const INBOX = { id: "account1://INBOX", accountId: "account1", path: "/INBOX", name: "Inbox", specialUse: ["inbox"] };
const ARCHIVE = { id: "account1://Archive", accountId: "account1", path: "/Archive", name: "Archive", specialUse: ["archives"] };
const TRASH = { id: "account1://Trash", accountId: "account1", path: "/Trash", name: "Trash", specialUse: ["trash"] };
const LOCAL = { id: "account2://Local", accountId: "account2", path: "/Local", name: "Local", specialUse: [] };

let nextId = 1;
function message(headerMessageId, folder, overrides = {}) {
  return {
    id: nextId++,
    headerMessageId,
    subject: "Scans",
    author: "Al <al@example.com>",
    date: new Date("2025-04-18T10:00:00Z"),
    size: 1234,
    folder,
    ...overrides,
  };
}

const bytes = (text) => new TextEncoder().encode(text);
const pdf = (partName, name, content) => ({ partName, name, contentType: "application/pdf", bytes: bytes(content) });

/** An indexer over `store` and `folders` (folder id to headers), with a fake daemon. */
function setup({ store = {}, folders = {}, port = fakeNativePort(), pageSize = 100 } = {}) {
  const messages = fakeMessagesApi(store, { folders, pageSize });
  const indexer = createIndexer({ messages, accounts: fakeAccountsApi([WORK, HOME]), daemon: connectDaemon(port) });
  return { indexer, messages, port };
}

const sent = (port, op) => port.sent.filter((m) => m.op === op).map(({ id, op: _, ...m }) => m);

// Deleting a message while Thunderbird is running.

test("a permanently deleted message loses its Location, Synthetic Message-IDs included", async () => {
  const plain = message("pcn@council", INBOX);
  const noId = message("md5:abcdef", ARCHIVE);
  const { indexer, messages, port } = setup({ pageSize: 1 });

  const summary = await indexer.removeMessages(messages.listOf([plain, noId]));

  assert.deepEqual(sent(port, "remove_location"), [
    { account: WORK_KEY, message_id: "pcn@council", folder: "/INBOX" },
    { account: WORK_KEY, message_id: await syntheticMessageId(noId), folder: "/Archive" },
  ]);
  assert.equal(messages.openLists.size, 0, "every page of the event's list was read");
  assert.deepEqual(summary, { messages: 2, failed: [] });
});

// Moving a message, to Trash or elsewhere.

test("a moved message has its Location moved, never indexed again", async () => {
  const before = message("pcn@council", INBOX);
  const after = { ...before, id: 99, folder: ARCHIVE };
  const { indexer, messages, port } = setup();

  await indexer.moveMessages(messages.listOf([before]), messages.listOf([after]));

  assert.deepEqual(sent(port, "move_location"), [
    { account: WORK_KEY, message_id: "pcn@council", folder: "/INBOX", to_folder: "/Archive" },
  ]);
  assert.deepEqual(sent(port, "record_sighting"), []);
  assert.deepEqual(messages.read, []);
});

test("messages moved together are paired by position across the pages of both lists", async () => {
  const before = [message("a@x", INBOX), message("b@x", INBOX), message("c@x", INBOX)];
  const after = before.map((m, i) => ({ ...m, id: 100 + i, folder: ARCHIVE }));
  const { indexer, messages, port } = setup({ pageSize: 2 });

  const summary = await indexer.moveMessages(messages.listOf(before), messages.listOf(after));

  assert.deepEqual(
    sent(port, "move_location").map((m) => [m.message_id, m.folder, m.to_folder]),
    [["a@x", "/INBOX", "/Archive"], ["b@x", "/INBOX", "/Archive"], ["c@x", "/INBOX", "/Archive"]],
  );
  assert.deepEqual(summary, { messages: 3, failed: [] });
});

test("a message moved to another Account takes its Sightings with it", async () => {
  const before = message("pcn@council", INBOX);
  const { indexer, messages, port } = setup();

  await indexer.moveMessages(messages.listOf([before]), messages.listOf([{ ...before, id: 99, folder: LOCAL }]));

  assert.deepEqual(sent(port, "move_location"), [
    { account: WORK_KEY, message_id: "pcn@council", folder: "/INBOX", to_folder: "/Local", to_account: HOME_KEY },
  ]);
});

test("deleting a message to Trash, which Thunderbird reports as a move, removes its Location", async () => {
  const before = message("pcn@council", INBOX);
  const { indexer, messages, port } = setup();

  await indexer.moveMessages(messages.listOf([before]), messages.listOf([{ ...before, id: 99, folder: TRASH }]));

  assert.deepEqual(sent(port, "move_location"), []);
  assert.deepEqual(sent(port, "remove_location"), [{ account: WORK_KEY, message_id: "pcn@council", folder: "/INBOX" }]);
});

// Re-index: Reconcile folder.

function inboxOf(entries) {
  const store = {};
  const headers = [];
  for (const [headerMessageId, attachments, extra = {}] of entries) {
    const h = message(headerMessageId, INBOX);
    store[h.id] = { attachments, ...extra };
    headers.push(h);
  }
  return { store, headers, folders: { [INBOX.id]: headers } };
}

test("indexing a folder then reconciles it with every Message-ID in it", async () => {
  const { store, folders, headers } = inboxOf([
    ["a@x", [pdf("1.2", "a.pdf", "a")]],
    ["md5:xyz", [pdf("1.2", "b.pdf", "b")]],
    ["c@x", []],
  ]);
  const { indexer, port } = setup({ store, folders, pageSize: 2 });

  const summary = await indexer.indexFolder(INBOX);

  const [reconcile] = sent(port, "reconcile_folder");
  assert.deepEqual(reconcile, {
    account: WORK_KEY,
    folder: "/INBOX",
    message_ids: ["a@x", await syntheticMessageId(headers[1]), "c@x"],
    more: false,
  });
  assert.equal(port.sent.at(-1).op, "reconcile_folder", "after every message was indexed");
  assert.deepEqual(summary.removed, { locations: 0, sightings: 0, blobs: 0 });
});

test("indexing a folder reports the running totals after every message, the last one included", async () => {
  const { store, folders } = inboxOf([
    ["a@x", [pdf("1.2", "a.pdf", "a")]],
    ["b@x", []],
    ["c@x", [pdf("1.2", "c.pdf", "c"), pdf("1.3", "d.pdf", "d")]],
  ]);
  const { indexer } = setup({ store, folders, pageSize: 2 });
  const seen = [];

  const summary = await indexer.indexFolder(INBOX, {
    onProgress: (t) => seen.push({ messages: t.messages, sightings: t.sightings, uploaded: t.uploaded, failed: t.failed.length }),
  });

  assert.deepEqual(seen, [
    { messages: 1, sightings: 1, uploaded: 1, failed: 0 },
    { messages: 2, sightings: 1, uploaded: 1, failed: 0 },
    { messages: 3, sightings: 3, uploaded: 3, failed: 0 },
  ]);
  assert.equal(summary.messages, 3);
});

test("a message that could not be indexed is still in the folder, so it is reconciled as present", async () => {
  const { store, folders } = inboxOf([["a@x", [pdf("1.2", "a.pdf", "a")]], ["b@x", [pdf("1.2", "b.pdf", "b")]]]);
  const { indexer, messages, port } = setup({ store, folders });
  messages.listAttachments = async () => {
    throw new Error("message body not downloaded");
  };

  const summary = await indexer.indexFolder(INBOX);

  assert.equal(summary.failed.length, 2);
  assert.deepEqual(sent(port, "reconcile_folder")[0].message_ids, ["a@x", "b@x"]);
});

test("reconciling reports what the daemon removed", async () => {
  const { store, folders } = inboxOf([["a@x", [pdf("1.2", "a.pdf", "a")]]]);
  const port = fakeNativePort({
    reconcile_folder: () => ({
      result: "folder_reconciled", locations: 3, sightings: 2, blobs: 1, skipped: [], has_more_skipped: false,
    }),
  });
  const { indexer } = setup({ store, folders, port });

  const summary = await indexer.indexFolder(INBOX);

  assert.deepEqual(summary.removed, { locations: 3, sightings: 2, blobs: 1 });
});

test("a folder the daemon left alone because it was listed empty is reported, not counted as removals", async () => {
  const port = fakeNativePort({
    reconcile_folder: () => ({
      result: "folder_reconciled", locations: 0, sightings: 0, blobs: 0, skipped: [], has_more_skipped: false, listed_empty: true,
    }),
  });
  const { indexer } = setup({ folders: { [INBOX.id]: [] }, port });

  const summary = await indexer.indexFolder(INBOX);

  assert.equal(summary.listedEmpty, true);
  assert.deepEqual(summary.removed, { locations: 0, sightings: 0, blobs: 0 });
});

test("a folder reconciled as usual is not reported as listed empty", async () => {
  const { indexer } = setup({ folders: { [INBOX.id]: [] } });
  const summary = await indexer.indexFolder(INBOX);
  assert.equal(summary.listedEmpty, false);
});

test("an emptied folder is reconciled too, so its deleted messages leave the Index", async () => {
  const { indexer, port } = setup({ folders: { [INBOX.id]: [] } });

  await indexer.indexFolder(INBOX);

  assert.deepEqual(sent(port, "reconcile_folder"), [{ account: WORK_KEY, folder: "/INBOX", message_ids: [], more: false }]);
});

test("a big folder's Message-IDs go in batches of one session", async () => {
  const long = "x".repeat(200);
  const count = Math.ceil((RECONCILE_BATCH_BYTES * 2.5) / 210);
  const { store, folders } = inboxOf(Array.from({ length: count }, (_, i) => [`${i}-${long}@x`, []]));
  const port = fakeNativePort({
    reconcile_folder: (m) => (m.more ? { result: "reconcile_continues", session: 42 } : undefined),
  });
  const { indexer } = setup({ store, folders, port });

  await indexer.indexFolder(INBOX);

  const batches = sent(port, "reconcile_folder");
  assert.equal(batches.length, 3);
  assert.deepEqual(batches.map((b) => [b.more, b.session]), [[true, undefined], [true, 42], [false, 42]]);
  assert.ok(batches.every((b) => JSON.stringify(b.message_ids).length <= RECONCILE_BATCH_BYTES));
  assert.deepEqual(batches.flatMap((b) => b.message_ids), Array.from({ length: count }, (_, i) => `${i}-${long}@x`));
});

test("a Re-index stopped by the native host going away does not reconcile", async () => {
  const { store, folders } = inboxOf([["a@x", [pdf("1.2", "a.pdf", "a")]], ["b@x", [pdf("1.2", "b.pdf", "b")]]]);
  const port = fakeNativePort();
  const { indexer } = setup({ store, folders, port });
  const post = port.postMessage;
  port.postMessage = (m) => {
    if (m.op === "check_blob") {
      port.postMessage = () => {};
      port.crash("No such native application dochound");
      return;
    }
    post(m);
  };

  await assert.rejects(indexer.indexFolder(INBOX), /No such native application/);
  assert.deepEqual(sent(port, "reconcile_folder"), []);
});

// Re-index: each message names the parts it has now.

test("indexing a message names every part it has a Sighting for, even one that could not be read", async () => {
  const { store, headers } = inboxOf([
    ["a@x", [pdf("1.2", "a.pdf", "a"), pdf("1.3", "b.pdf", "b"), { partName: "1.4", name: "notes.txt", contentType: "text/plain", bytes: bytes("n") }]],
  ]);
  const { indexer, messages, port } = setup({ store });
  const read = messages.getAttachmentFile;
  messages.getAttachmentFile = async (id, part) => {
    if (part === "1.3") throw new Error("offline");
    return read(id, part);
  };

  await indexer.indexMessage(headers[0]);

  assert.deepEqual(sent(port, "reconcile_message"), [
    { account: WORK_KEY, message_id: "a@x", folder: "/INBOX", part_names: ["1.2", "1.3"] },
  ]);
});

// Re-index: Skipped Sightings checked again under the current settings.

test("after the size limit is raised, a Re-index sends the bytes of Attachments skipped as too large", async () => {
  const settings = { max_attachment_size: 4 };
  const { store, folders } = inboxOf([["big@x", [pdf("1.2", "scan.pdf", "a big scan")]]]);
  const { indexer, port } = setup({ store, folders, port: fakeNativePort({ settings }) });
  await indexer.indexFolder(INBOX);
  assert.deepEqual(sent(port, "record_sighting").map((s) => s.skip_reason), ["too_large"]);
  assert.deepEqual(sent(port, "upload_blob"), []);

  settings.max_attachment_size = 1024;
  const summary = await indexer.indexFolder(INBOX);

  assert.deepEqual(sent(port, "record_sighting").map((s) => s.skip_reason ?? null), ["too_large", null]);
  assert.equal(Buffer.from(sent(port, "upload_blob")[0].data, "base64").toString(), "a big scan");
  assert.equal(summary.uploaded, 1);
});

test("after an Account opts in to encrypted mail, a Re-index indexes its Encrypted Sightings and drops the placeholder", async () => {
  const settings = { accounts: {} };
  const { store, folders } = inboxOf([["sealed@x", [pdf("1.2", "contract.pdf", "signed contract")], { encrypted: "smime" }]]);
  const { indexer, port } = setup({ store, folders, port: fakeNativePort({ settings }) });
  await indexer.indexFolder(INBOX);
  assert.deepEqual(sent(port, "reconcile_message").map((m) => m.part_names), [["1"]]);

  settings.accounts = { "al@example.com/imap": { encrypted_mail: true } };
  await indexer.indexFolder(INBOX);

  const sightings = sent(port, "record_sighting");
  assert.deepEqual(sightings.at(-1).filename, "contract.pdf");
  assert.equal(sightings.at(-1).skip_reason, undefined);
  assert.equal(sent(port, "upload_blob").length, 1);
  assert.deepEqual(
    sent(port, "reconcile_message").map((m) => m.part_names),
    [["1"], ["1.2"]],
    "the encrypted part '1' is no longer named, so its Skipped Sighting goes",
  );
});

test("after an Account opts out of encrypted mail again, a Re-index names only the encrypted part", async () => {
  const settings = { accounts: { "al@example.com/imap": { encrypted_mail: true } } };
  const { store, folders } = inboxOf([["sealed@x", [pdf("1.2", "contract.pdf", "signed contract")], { encrypted: "pgp" }]]);
  const { indexer, port } = setup({ store, folders, port: fakeNativePort({ settings }) });
  await indexer.indexFolder(INBOX);

  settings.accounts = {};
  await indexer.indexFolder(INBOX);

  assert.deepEqual(sent(port, "reconcile_message").map((m) => m.part_names), [["1.2"], ["1"]]);
});

test("Skipped Sightings the folder still has after a Re-index are counted by reason", async () => {
  const { store, folders } = inboxOf([["a@x", []]]);
  const port = fakeNativePort({
    reconcile_folder: () => ({
      result: "folder_reconciled",
      locations: 0,
      sightings: 0,
      blobs: 0,
      skipped: [
        { message_id: "a@x", synthetic: false, part_name: "1.2", filename: "huge.pdf", skip_reason: "too_large" },
        { message_id: "b@x", synthetic: false, part_name: "1", filename: "smime.p7m", skip_reason: "encrypted" },
        { message_id: "c@x", synthetic: false, part_name: "1.3", filename: "big.tif", skip_reason: "too_large" },
      ],
      has_more_skipped: false,
    }),
  });
  const { indexer } = setup({ store, folders, port });

  const summary = await indexer.indexFolder(INBOX);

  assert.deepEqual(summary.stillSkipped, { encrypted: 1, too_large: 2, excluded_file_type: 0 });
});

// Seam 2: indexing new mail as it arrives, driven by fake
// `messages.onNewMailReceived` events through fake Thunderbird APIs and a
// fake native port.

import { test } from "node:test";
import assert from "node:assert/strict";

import { createIndexer } from "../core/indexer.js";
import { createNewMailWatcher, newMailUpdate } from "../core/new-mail.js";
import { connectDaemon } from "../core/daemon-client.js";
import { fakeAccountsApi, fakeMessagesApi, fakeNativePort } from "./fakes.js";

const WORK = { id: "account1", name: "Work", type: "imap", identities: [{ id: "id1", email: "al@example.com" }] };
const HOME = { id: "account2", name: "Home", type: "pop3", identities: [{ id: "id2", email: "me@home.example" }] };
const WORK_KEY = "al@example.com/imap";
const HOME_KEY = "me@home.example/pop3";

const INBOX = { id: "account1://INBOX", accountId: "account1", path: "/INBOX", name: "Inbox" };
const HOME_INBOX = { id: "account2://Inbox", accountId: "account2", path: "/Inbox", name: "Inbox" };

const bytes = (text) => new TextEncoder().encode(text);
const pdf = (text, name = "scan.pdf", partName = "1.2") => ({ partName, name, contentType: "application/pdf", bytes: bytes(text) });

function header(id, folder) {
  return {
    id,
    headerMessageId: `msg-${id}@example.com`,
    subject: `Message ${id}`,
    author: "Sender <sender@example.com>",
    date: new Date("2026-12-01T09:00:00Z"),
    folder,
  };
}

/** A MessageList as Thunderbird passes it to onNewMailReceived. */
const listOf = (...headers) => ({ id: null, messages: headers });

/** `optIns` maps an Account key to its opt-ins, as the daemon's Settings hold them. */
function setup({ store, optIns = {}, settings = {}, port, folders, pageSize } = {}) {
  port ??= fakeNativePort({ settings: { accounts: optIns, ...settings } });
  const messages = fakeMessagesApi(store, { folders, pageSize });
  const accounts = fakeAccountsApi([WORK, HOME]);
  const daemon = connectDaemon(port);
  const indexer = createIndexer({ messages, accounts, daemon });
  const watcher = createNewMailWatcher({ messages, accounts, daemon, indexer });
  return { watcher, port, messages };
}

const ops = (port, op) => port.sent.filter((m) => m.op === op);

test("new mail is not indexed for an Account that has not opted in", async () => {
  const { watcher, port, messages } = setup({ store: { 1: { attachments: [pdf("fine")] } } });

  await watcher.onNewMail(INBOX, listOf(header(1, INBOX)));

  assert.deepEqual(ops(port, "record_sighting"), []);
  assert.deepEqual(ops(port, "upload_blob"), []);
  assert.deepEqual(messages.read, []);
});

test("new mail is indexed for an Account opted in to new mail", async () => {
  const { watcher, port } = setup({
    store: { 1: { attachments: [pdf("fine")] } },
    optIns: { [WORK_KEY]: { new_mail: true } },
  });

  await watcher.onNewMail(INBOX, listOf(header(1, INBOX)));

  const [sighting] = ops(port, "record_sighting");
  assert.equal(sighting.account.key, WORK_KEY);
  assert.equal(sighting.message_id, "msg-1@example.com");
  assert.equal(sighting.folder, "/INBOX");
  assert.equal(ops(port, "upload_blob").length, 1);
});

test("turning new mail on for one Account indexes only that Account's new mail", async () => {
  const { watcher, port } = setup({
    store: { 1: { attachments: [pdf("work scan")] }, 2: { attachments: [pdf("home scan")] } },
    optIns: { [HOME_KEY]: { new_mail: true }, [WORK_KEY]: { encrypted_mail: true } },
  });

  await Promise.all([
    watcher.onNewMail(INBOX, listOf(header(1, INBOX))),
    watcher.onNewMail(HOME_INBOX, listOf(header(2, HOME_INBOX))),
  ]);

  assert.deepEqual(ops(port, "record_sighting").map((s) => s.account.key), [HOME_KEY]);
});

test("a burst of new mail events reads the settings once, not once per message", async () => {
  const store = {};
  for (let id = 1; id <= 6; id++) store[id] = { attachments: [pdf(`scan ${id}`)] };
  const { watcher, port } = setup({ store, optIns: { [WORK_KEY]: { new_mail: true } } });

  await Promise.all([
    watcher.onNewMail(INBOX, listOf(header(1, INBOX), header(2, INBOX), header(3, INBOX))),
    watcher.onNewMail(INBOX, listOf(header(4, INBOX))),
    watcher.onNewMail(INBOX, listOf(header(5, INBOX), header(6, INBOX))),
  ]);

  assert.equal(ops(port, "get_settings").length, 1);
  assert.equal(ops(port, "record_sighting").length, 6);
});

test("new mail arriving after a burst is handled reads the settings again", async () => {
  const { watcher, port } = setup({
    store: { 1: { attachments: [pdf("one")] }, 2: { attachments: [pdf("two")] } },
    optIns: { [WORK_KEY]: { new_mail: true } },
  });

  await watcher.onNewMail(INBOX, listOf(header(1, INBOX)));
  await watcher.onNewMail(INBOX, listOf(header(2, INBOX)));

  // A later burst sees settings changed in between, such as an opt-out.
  assert.equal(ops(port, "get_settings").length, 2);
});

test("new mail goes through Check Blob: a Blob the daemon knows gets only a Sighting", async () => {
  const known = pdf("already indexed");
  const { createHash } = await import("node:crypto");
  const hash = createHash("sha256").update(known.bytes).digest("hex");
  const { watcher, port } = setup({
    store: { 1: { attachments: [known] } },
    port: fakeNativePort({ knownBlobs: [hash], settings: { accounts: { [WORK_KEY]: { new_mail: true } } } }),
  });

  await watcher.onNewMail(INBOX, listOf(header(1, INBOX)));

  assert.deepEqual(ops(port, "record_sighting").map((s) => s.hash), [hash]);
  assert.deepEqual(ops(port, "upload_blob"), []);
});

test("new mail goes through the skip rules: too large, excluded and encrypted are Skipped Sightings", async () => {
  const { watcher, port, messages } = setup({
    store: {
      1: { attachments: [pdf("x".repeat(100), "big.pdf"), { ...pdf("photo", "photo.png", "1.3"), contentType: "image/png" }] },
      2: { attachments: [pdf("secret")], encrypted: "smime" },
    },
    optIns: { [WORK_KEY]: { new_mail: true } },
    settings: { max_attachment_size: 10, file_types_denied: ["png"] },
  });

  await watcher.onNewMail(INBOX, listOf(header(1, INBOX), header(2, INBOX)));

  assert.deepEqual(
    ops(port, "record_sighting").map((s) => [s.filename, s.skip_reason]),
    [["big.pdf", "too_large"], ["photo.png", "excluded_file_type"], ["smime.p7m", "encrypted"]],
  );
  assert.deepEqual(ops(port, "upload_blob"), []);
  assert.deepEqual(messages.read, []);
  assert.deepEqual(messages.decrypted, []);
});

test("an opted-in Account's new mail that spans several pages is indexed in full", async () => {
  const store = {};
  const headers = [];
  for (let id = 1; id <= 5; id++) {
    store[id] = { attachments: [pdf(`scan ${id}`)] };
    headers.push(header(id, INBOX));
  }
  const { watcher, port, messages } = setup({ store, optIns: { [WORK_KEY]: { new_mail: true } }, folders: { inbox: headers }, pageSize: 2 });
  // Thunderbird hands over the first page; the rest come from continueList.
  const first = await messages.list("inbox");

  await watcher.onNewMail(INBOX, first);

  assert.equal(ops(port, "record_sighting").length, 5);
  assert.equal(messages.openLists.size, 0);
});

test("a paged list of new mail for an Account not opted in is closed without reading it", async () => {
  const store = {};
  const headers = [];
  for (let id = 1; id <= 5; id++) {
    store[id] = { attachments: [pdf(`scan ${id}`)] };
    headers.push(header(id, INBOX));
  }
  const { watcher, port, messages } = setup({ store, folders: { inbox: headers }, pageSize: 2 });
  const first = await messages.list("inbox");

  await watcher.onNewMail(INBOX, first);

  assert.deepEqual(ops(port, "record_sighting"), []);
  assert.equal(messages.openLists.size, 0);
});

test("the new mail opt-in is changed for one Account at a time", () => {
  assert.deepEqual(newMailUpdate(WORK_KEY, true), { accounts: { [WORK_KEY]: { new_mail: true } } });
  assert.deepEqual(newMailUpdate(HOME_KEY, false), { accounts: { [HOME_KEY]: { new_mail: false } } });
});

// Seam 2: the add-on indexing core, driven through fake Thunderbird APIs and
// a fake native port.

import { test } from "node:test";
import assert from "node:assert/strict";

import { accountKey, createIndexer, CHUNK_SIZE } from "../core/indexer.js";
import { connectDaemon } from "../core/daemon-client.js";
import { fakeAccountsApi, fakeMessagesApi, fakeNativePort } from "./fakes.js";

const IMAP_ACCOUNT = {
  id: "account1",
  name: "Work",
  type: "imap",
  identities: [
    { id: "id1", email: "Al@Example.COM" },
    { id: "id2", email: "alias@example.com" },
  ],
};

const SHA256_OF_ABC = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

function header(overrides = {}) {
  return {
    id: 17,
    headerMessageId: "pcn-4711@council.example",
    subject: "Your penalty charge notice",
    author: "Council <noreply@council.example>",
    date: new Date("2025-04-18T10:00:00Z"),
    folder: { accountId: "account1", path: "/INBOX", name: "Inbox" },
    ...overrides,
  };
}

function setup(attachments, { port = fakeNativePort() } = {}) {
  const indexer = createIndexer({
    messages: fakeMessagesApi({ 17: { attachments } }),
    accounts: fakeAccountsApi([IMAP_ACCOUNT]),
    daemon: connectDaemon(port),
  });
  return { indexer, port };
}

const pdf = (bytes, partName = "1.2", name = "pcn.pdf") => ({
  partName,
  name,
  contentType: "application/pdf",
  bytes,
});

test("an Account is keyed by its default identity's email address and account type", () => {
  assert.equal(accountKey(IMAP_ACCOUNT), "al@example.com/imap");
  assert.equal(
    accountKey({ ...IMAP_ACCOUNT, type: "pop3", identities: [{ email: " me@home.example " }] }),
    "me@home.example/pop3",
  );
});

test("an Account without an identity, such as Local Folders, is keyed by its name", () => {
  assert.equal(
    accountKey({ id: "account9", name: "Local Folders", type: "none", identities: [] }),
    "local folders/none",
  );
});

test("indexing a message records a Sighting with the Account key, Message-ID and SHA-256", async () => {
  const { indexer, port } = setup([pdf(new TextEncoder().encode("abc"))]);

  await indexer.indexMessage(header());

  const [sighting] = port.sent.filter((m) => m.op === "record_sighting");
  assert.deepEqual(
    { ...sighting, id: undefined },
    {
      id: undefined,
      op: "record_sighting",
      account: { key: "al@example.com/imap", id_hint: "account1" },
      message_id: "pcn-4711@council.example",
      synthetic: false,
      part_name: "1.2",
      hash: SHA256_OF_ABC,
      filename: "pcn.pdf",
      subject: "Your penalty charge notice",
      author: "Council <noreply@council.example>",
      date: Date.parse("2025-04-18T10:00:00Z"),
      folder: "/INBOX",
    },
  );
});

test("a message without a Message-ID is indexed under a Synthetic Message-ID marked synthetic", async () => {
  const { indexer, port } = setup([pdf(new TextEncoder().encode("abc"))]);
  const noId = header({ headerMessageId: "md5:1B2M2Y8AsgTpgAmY7PhCfg==", size: 48213 });

  const summary = await indexer.indexMessage(noId);
  await indexer.indexMessage({ ...noId, headerMessageId: "md5:somethingElse==" });

  const sightings = port.sent.filter((m) => m.op === "record_sighting");
  assert.equal(summary.indexed, 1);
  assert.ok(sightings.every((m) => m.synthetic === true));
  assert.match(sightings[0].message_id, /^synthetic:[0-9a-f]{64}$/);
  assert.equal(sightings[1].message_id, sightings[0].message_id, "the same message, the same Synthetic Message-ID");
});

test("a small Attachment is uploaded in one base64 chunk marked done", async () => {
  const { indexer, port } = setup([pdf(new TextEncoder().encode("abc"))]);

  const summary = await indexer.indexMessage(header());

  const uploads = port.sent.filter((m) => m.op === "upload_blob");
  assert.deepEqual(
    uploads.map(({ id, ...m }) => m),
    [{ op: "upload_blob", hash: SHA256_OF_ABC, mime: "application/pdf", offset: 0, data: "YWJj", done: true }],
  );
  assert.deepEqual(summary, { sightings: 1, uploaded: 1, indexed: 1, failed: [] });
});

test("a large Attachment is uploaded in chunks of 512 KiB, in order, and arrives intact", async () => {
  const size = 2 * CHUNK_SIZE + 1000;
  const bytes = new Uint8Array(size).map((_, i) => (i * 31) % 251);
  const { indexer, port } = setup([pdf(bytes)]);

  await indexer.indexMessage(header());

  const uploads = port.sent.filter((m) => m.op === "upload_blob");
  assert.equal(CHUNK_SIZE, 512 * 1024);
  assert.deepEqual(
    uploads.map((m) => [m.offset, Buffer.from(m.data, "base64").length, m.done]),
    [
      [0, CHUNK_SIZE, false],
      [CHUNK_SIZE, CHUNK_SIZE, false],
      [2 * CHUNK_SIZE, 1000, true],
    ],
  );
  const hash = uploads[0].hash;
  assert.ok(uploads.every((m) => m.hash === hash));
  assert.deepEqual(port.uploads.get(hash), bytes);
});

test("an empty Attachment is uploaded as a single empty chunk", async () => {
  const { indexer, port } = setup([pdf(new Uint8Array(0))]);
  await indexer.indexMessage(header());
  const uploads = port.sent.filter((m) => m.op === "upload_blob");
  assert.deepEqual(uploads.map((m) => [m.offset, m.data, m.done]), [[0, "", true]]);
});

test("for a Blob the daemon already knows, only the Sighting is sent and no bytes", async () => {
  const port = fakeNativePort({ knownBlobs: [SHA256_OF_ABC] });
  const { indexer } = setup([pdf(new TextEncoder().encode("abc"))], { port });

  const summary = await indexer.indexMessage(header());

  assert.deepEqual(
    port.sent.map((m) => m.op),
    ["check_blob", "record_sighting"],
  );
  assert.equal(port.sent[0].hash, SHA256_OF_ABC);
  assert.deepEqual(summary, { sightings: 1, uploaded: 0, indexed: 1, failed: [] });
});

test("for an unknown Blob, the add-on checks first, records the Sighting, then sends the bytes", async () => {
  const { indexer, port } = setup([pdf(new TextEncoder().encode("abc"))]);

  await indexer.indexMessage(header());

  assert.deepEqual(
    port.sent.map((m) => m.op),
    ["check_blob", "record_sighting", "upload_blob"],
  );
});

test("a Blob whose Job failed is sent again", async () => {
  const port = fakeNativePort({
    check_blob: () => ({ result: "blob_checked", known: false, job: "failed" }),
  });
  const { indexer } = setup([pdf(new TextEncoder().encode("abc"))], { port });

  await indexer.indexMessage(header());

  assert.equal(port.sent.filter((m) => m.op === "upload_blob").length, 1);
});

test("PDFs and PNG, JPEG, WebP and TIFF images are sent; other Attachments are left alone", async () => {
  const at = (partName, name, contentType) => ({ partName, name, contentType, bytes: new Uint8Array([1]) });
  const { indexer, port } = setup([
    at("1.2", "photo.png", "image/png"),
    at("1.3", "Statement.PDF", "application/octet-stream"),
    at("1.4", "receipt.jpeg", "image/jpeg"),
    at("1.5", "IMG_0042.JPG", "application/octet-stream"),
    at("1.6", "fax.tif", "image/tiff"),
    at("1.7", "screen.webp", "image/webp"),
    at("1.8", "logo.svg", "image/svg+xml"),
    at("1.9", "notes.txt", "text/plain"),
    at("1.10", "animation.gif", "image/gif"),
  ]);

  const summary = await indexer.indexMessage(header());

  assert.deepEqual(
    port.sent.filter((m) => m.op === "record_sighting").map((m) => m.filename),
    ["photo.png", "Statement.PDF", "receipt.jpeg", "IMG_0042.JPG", "fax.tif", "screen.webp"],
  );
  assert.equal(summary.sightings, 6);
});

test("a failed upload is reported and the message's other Attachments still go through", async () => {
  const port = fakeNativePort({
    upload_blob: (m) =>
      m.offset === 0 && Buffer.from(m.data, "base64").toString() === "bad"
        ? { result: "error", code: "hash_mismatch", message: "bytes changed" }
        : undefined,
  });
  const { indexer } = setup(
    [pdf(new TextEncoder().encode("bad"), "1.2", "a.pdf"), pdf(new TextEncoder().encode("abc"), "1.3", "b.pdf")],
    { port },
  );

  const summary = await indexer.indexMessage(header());

  assert.equal(summary.indexed, 1);
  assert.equal(summary.failed.length, 1);
  assert.equal(summary.failed[0].filename, "a.pdf");
  assert.match(summary.failed[0].error, /bytes changed/);
});

test("requests fail cleanly when the native host goes away", async () => {
  const port = fakeNativePort({ text_search: () => ({ result: "never" }) });
  port.postMessage = () => {}; // the host never answers
  const daemon = connectDaemon(port);

  const pending = daemon.request({ op: "text_search", query: "parking" });
  port.crash("No such native application dochound");

  await assert.rejects(pending, /No such native application/);
});

// Index folder.

const ALL_MAIL = { id: "account1://[Gmail]/All Mail", accountId: "account1", path: "/[Gmail]/All Mail", name: "All Mail" };

/** A folder of `count` messages, each with one PDF; `bytesOf(i)` gives message i's PDF. */
function folderSetup(count, bytesOf, { port = fakeNativePort(), pageSize = 100 } = {}) {
  const store = {};
  const headers = [];
  for (let i = 0; i < count; i++) {
    const id = 1000 + i;
    store[id] = { attachments: [pdf(bytesOf(i), "1.2", `doc-${i}.pdf`)] };
    headers.push(header({ id, headerMessageId: `msg-${i}@example.com`, folder: ALL_MAIL }));
  }
  const messages = fakeMessagesApi(store, { folders: { [ALL_MAIL.id]: headers }, pageSize });
  const indexer = createIndexer({
    messages,
    accounts: fakeAccountsApi([IMAP_ACCOUNT]),
    daemon: connectDaemon(port),
  });
  return { indexer, port, messages };
}

const distinct = (i) => new TextEncoder().encode(`pdf number ${i}`);

test("Index folder pages through the whole folder and queues every Attachment", async () => {
  const { indexer, port, messages } = folderSetup(250, distinct);

  const summary = await indexer.indexFolder(ALL_MAIL);

  const sightings = port.sent.filter((m) => m.op === "record_sighting");
  assert.equal(sightings.length, 250);
  assert.deepEqual(
    new Set(sightings.map((m) => m.message_id)),
    new Set(Array.from({ length: 250 }, (_, i) => `msg-${i}@example.com`)),
  );
  assert.ok(sightings.every((m) => m.folder === "/[Gmail]/All Mail"));
  assert.equal(messages.openLists.size, 0, "every page was fetched");
  assert.deepEqual(summary, { messages: 250, sightings: 250, uploaded: 250, indexed: 250, failed: [] });
});

test("a PDF in several messages of a folder is sent once", async () => {
  const same = new TextEncoder().encode("the same PDF");
  const { indexer, port } = folderSetup(3, () => same);

  const summary = await indexer.indexFolder(ALL_MAIL);

  assert.equal(port.sent.filter((m) => m.op === "record_sighting").length, 3);
  assert.equal(port.sent.filter((m) => m.op === "upload_blob").length, 1);
  assert.equal(summary.uploaded, 1);
});

test("re-indexing an already-indexed folder sends no bytes again", async () => {
  const { indexer, port } = folderSetup(120, distinct);
  await indexer.indexFolder(ALL_MAIL);
  const before = port.sent.length;

  const summary = await indexer.indexFolder(ALL_MAIL);

  const again = port.sent.slice(before);
  assert.equal(again.filter((m) => m.op === "upload_blob").length, 0);
  assert.equal(again.filter((m) => m.op === "record_sighting").length, 120);
  assert.equal(summary.uploaded, 0);
});

test("an empty folder indexes nothing", async () => {
  const { indexer, port } = folderSetup(0, distinct);
  const summary = await indexer.indexFolder(ALL_MAIL);
  assert.equal(port.sent.length, 0);
  assert.deepEqual(summary, { messages: 0, sightings: 0, uploaded: 0, indexed: 0, failed: [] });
});

test("a message whose Attachments can't be listed is reported and the folder carries on", async () => {
  const { indexer, messages } = folderSetup(3, distinct);
  const listAttachments = messages.listAttachments;
  messages.listAttachments = async (id) => {
    if (id === 1001) throw new Error("message body not downloaded");
    return listAttachments(id);
  };

  const summary = await indexer.indexFolder(ALL_MAIL);

  assert.equal(summary.messages, 3);
  assert.equal(summary.sightings, 2);
  assert.deepEqual(summary.failed, [{ filename: "msg-1@example.com", error: "message body not downloaded" }]);
});

test("Index folder stops, rather than failing every message, when the native host goes away", async () => {
  const port = fakeNativePort();
  const { indexer } = folderSetup(50, distinct, { port });
  const post = port.postMessage;
  port.postMessage = (m) => {
    if (m.op === "check_blob" && port.sent.filter((x) => x.op === "check_blob").length === 3) {
      port.postMessage = () => {};
      port.crash("No such native application dochound");
      return;
    }
    post(m);
  };

  await assert.rejects(indexer.indexFolder(ALL_MAIL), /No such native application/);
  assert.equal(port.sent.filter((m) => m.op === "record_sighting").length, 3);
});

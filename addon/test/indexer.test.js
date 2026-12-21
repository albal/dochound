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

test("a small Attachment is uploaded in one base64 chunk marked done", async () => {
  const { indexer, port } = setup([pdf(new TextEncoder().encode("abc"))]);

  const summary = await indexer.indexMessage(header());

  const uploads = port.sent.filter((m) => m.op === "upload_blob");
  assert.deepEqual(
    uploads.map(({ id, ...m }) => m),
    [{ op: "upload_blob", hash: SHA256_OF_ABC, mime: "application/pdf", offset: 0, data: "YWJj", done: true }],
  );
  assert.deepEqual(summary, { sightings: 1, indexed: 1, failed: [] });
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

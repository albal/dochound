// Seam 2: the add-on indexing core, driven through fake Thunderbird APIs and
// a fake native port.

import { test } from "node:test";
import assert from "node:assert/strict";

import { accountKey, createIndexer, CHUNK_SIZE, plainAttachments } from "../core/indexer.js";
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
  assert.deepEqual(summary, { sightings: 1, skipped: 0, uploaded: 1, indexed: 1, failed: [] });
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
    ["get_settings", "check_blob", "record_sighting", "reconcile_message"],
  );
  assert.equal(port.sent[1].hash, SHA256_OF_ABC);
  assert.deepEqual(summary, { sightings: 1, skipped: 0, uploaded: 0, indexed: 1, failed: [] });
});

test("for an unknown Blob, the add-on checks first, records the Sighting, then sends the bytes", async () => {
  const { indexer, port } = setup([pdf(new TextEncoder().encode("abc"))]);

  await indexer.indexMessage(header());

  assert.deepEqual(
    port.sent.map((m) => m.op),
    ["get_settings", "check_blob", "record_sighting", "upload_blob", "reconcile_message"],
  );
});

test("a Blob whose Job failed is not sent again by indexing: only Retry re-runs it", async () => {
  const port = fakeNativePort({
    check_blob: () => ({ result: "blob_checked", known: true, job: "failed", error: "damaged PDF" }),
  });
  const { indexer } = setup([pdf(new TextEncoder().encode("abc"))], { port });

  const summary = await indexer.indexMessage(header());

  assert.equal(port.sent.filter((m) => m.op === "upload_blob").length, 0);
  assert.equal(summary.sightings, 1);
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
  assert.deepEqual(summary, {
    messages: 250,
    sightings: 250,
    skipped: 0,
    uploaded: 250,
    indexed: 250,
    failed: [],
    removed: { locations: 0, sightings: 0, blobs: 0 },
    listedEmpty: false,
    stillSkipped: { encrypted: 0, too_large: 0, excluded_file_type: 0 },
  });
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

test("an empty folder indexes nothing, and is only reconciled", async () => {
  const { indexer, port } = folderSetup(0, distinct);
  const summary = await indexer.indexFolder(ALL_MAIL);
  assert.deepEqual(port.sent.map((m) => m.op), ["reconcile_folder"], "not even the settings are read");
  assert.equal(summary.messages, 0);
  assert.equal(summary.sightings, 0);
});

test("a message that can't be read is reported and the folder carries on", async () => {
  const { indexer, messages } = folderSetup(3, distinct);
  const getFull = messages.getFull;
  messages.getFull = async (id, options) => {
    if (id === 1001) throw new Error("Error reading message 1001");
    return getFull(id, options);
  };

  const summary = await indexer.indexFolder(ALL_MAIL);

  assert.equal(summary.messages, 3);
  assert.equal(summary.sightings, 2);
  assert.deepEqual(summary.failed, [{ filename: "msg-1@example.com", error: "Error reading message 1001" }]);
});

test("a plain message is read once: its Attachments come from getFull, without listAttachments", async () => {
  const { indexer, messages } = folderSetup(3, distinct);
  const listed = [];
  const listAttachments = messages.listAttachments;
  messages.listAttachments = async (id) => {
    listed.push(id);
    return listAttachments(id);
  };

  const summary = await indexer.indexFolder(ALL_MAIL);

  assert.deepEqual(listed, []);
  assert.equal(summary.sightings, 3);
  assert.equal(summary.uploaded, 3);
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

// Skipped Sightings: too large, excluded file type and encrypted mail.

const MiB = 1024 * 1024;
const at = (partName, name, contentType, size = 3) => ({ partName, name, contentType, bytes: new Uint8Array(size).fill(7) });

/** Indexes one message (`store` entry 17) under daemon `settings`; `accountList` defaults to IMAP_ACCOUNT. */
async function indexWith(entry, { settings = {}, accountList = [IMAP_ACCOUNT], folder } = {}) {
  const port = fakeNativePort({ settings });
  const messages = fakeMessagesApi({ 17: entry });
  const indexer = createIndexer({ messages, accounts: fakeAccountsApi(accountList), daemon: connectDaemon(port) });
  const summary = await indexer.indexMessage(header(folder ? { folder } : {}));
  const sightings = port.sent.filter((m) => m.op === "record_sighting");
  return { port, messages, summary, sightings };
}

const bytesSent = (port) => port.sent.filter((m) => ["check_blob", "upload_blob"].includes(m.op));

test("an Attachment over the size limit is a Skipped Sighting 'too large' and its bytes are never read", async () => {
  const { port, messages, summary, sightings } = await indexWith(
    { attachments: [at("1.2", "scan.pdf", "application/pdf", 2 * MiB)] },
    { settings: { max_attachment_size: MiB } },
  );

  assert.equal(sightings.length, 1);
  assert.equal(sightings[0].skip_reason, "too_large");
  assert.equal(sightings[0].hash, undefined, "a Skipped Sighting has no hash");
  assert.equal(sightings[0].filename, "scan.pdf");
  assert.equal(sightings[0].part_name, "1.2");
  assert.deepEqual(messages.read, []);
  assert.deepEqual(bytesSent(port), []);
  assert.deepEqual(summary, { sightings: 1, skipped: 1, uploaded: 0, indexed: 0, failed: [] });
});

test("an Attachment exactly at the size limit is indexed", async () => {
  const { sightings, port } = await indexWith(
    { attachments: [at("1.2", "scan.pdf", "application/pdf", MiB)] },
    { settings: { max_attachment_size: MiB } },
  );
  assert.equal(sightings[0].skip_reason, undefined);
  assert.equal(port.sent.filter((m) => m.op === "upload_blob").length, 2);
});

test("the default size limit is the daemon's 50 MiB", async () => {
  const { sightings } = await indexWith({ attachments: [at("1.2", "big.pdf", "application/pdf", 50 * MiB + 1)] });
  assert.equal(sightings[0].skip_reason, "too_large");
});

test("a denied file type is a Skipped Sighting 'excluded file type', JPEG under either extension", async () => {
  const { port, messages, sightings, summary } = await indexWith(
    {
      attachments: [
        at("1.2", "photo.jpeg", "image/jpeg"),
        at("1.3", "IMG_1.JPG", "application/octet-stream"),
        at("1.4", "invoice.pdf", "application/pdf"),
      ],
    },
    { settings: { file_types_denied: ["jpg"] } },
  );

  assert.deepEqual(
    sightings.map((s) => [s.filename, s.skip_reason ?? null]),
    [["photo.jpeg", "excluded_file_type"], ["IMG_1.JPG", "excluded_file_type"], ["invoice.pdf", null]],
  );
  assert.deepEqual(messages.read, [[17, "1.4"]], "only the PDF's bytes were read");
  assert.equal(bytesSent(port).filter((m) => m.op === "check_blob").length, 1);
  assert.equal(summary.skipped, 2);
});

test("with an allow list, other types DocHound could extract are Skipped Sightings 'excluded file type'", async () => {
  const { sightings } = await indexWith(
    {
      attachments: [
        at("1.2", "scan.tif", "image/tiff"),
        at("1.3", "invoice", "application/pdf"), // no extension: typed by MIME type
        at("1.4", "notes.txt", "text/plain"),
      ],
    },
    { settings: { file_types_allowed: ["pdf"] } },
  );

  assert.deepEqual(
    sightings.map((s) => [s.filename, s.skip_reason ?? null]),
    [["scan.tif", "excluded_file_type"], ["invoice", null]],
    "a type DocHound can't extract is not a Sighting at all",
  );
});

test("an encrypted S/MIME message is one Skipped Sighting 'encrypted' and is never decrypted", async () => {
  const { port, messages, sightings, summary } = await indexWith({
    encrypted: "smime",
    attachments: [at("1.2", "contract.pdf", "application/pdf")],
  });

  assert.deepEqual(messages.decrypted, [], "neither listAttachments nor getAttachmentFile ran");
  assert.deepEqual(messages.read, []);
  assert.deepEqual(bytesSent(port), []);
  assert.equal(sightings.length, 1);
  assert.equal(sightings[0].skip_reason, "encrypted");
  assert.equal(sightings[0].hash, undefined);
  assert.equal(sightings[0].part_name, "1", "the encrypted MIME part stands for the message's Attachments");
  assert.equal(sightings[0].filename, "smime.p7m", "an encrypted Attachment's real name is itself encrypted");
  assert.equal(sightings[0].message_id, "pcn-4711@council.example");
  assert.deepEqual(summary, { sightings: 1, skipped: 1, uploaded: 0, indexed: 0, failed: [] });
});

test("a PGP/MIME encrypted message is a Skipped Sighting 'encrypted' too", async () => {
  const { messages, sightings } = await indexWith({
    encrypted: "pgp",
    attachments: [at("1.2", "contract.pdf", "application/pdf")],
  });
  assert.deepEqual(messages.decrypted, []);
  assert.deepEqual(sightings.map((s) => [s.part_name, s.skip_reason]), [["1", "encrypted"]]);
});

test("getFull's tree gives the Attachments listAttachments would: named parts, not what is inside them", () => {
  const full = {
    partName: "1",
    contentType: "multipart/mixed",
    decryptionStatus: "none",
    headers: {},
    parts: [
      { partName: "1.1", contentType: "multipart/alternative", headers: {}, parts: [
        { partName: "1.1.1", contentType: "text/plain", headers: {}, body: "hi" },
        { partName: "1.1.2", contentType: "text/html", headers: {}, body: "<p>hi</p>" },
      ] },
      { partName: "1.2", contentType: "application/pdf", name: "scan.pdf", size: 1234, headers: {} },
      { partName: "1.3", contentType: "image/png", name: "", size: 10, headers: {} },
      { partName: "1.4", contentType: "message/rfc822", name: "fwd.eml", size: 99, headers: {}, parts: [
        { partName: "1.4.1", contentType: "application/pdf", name: "inner.pdf", size: 5, headers: {} },
      ] },
    ],
  };
  assert.deepEqual(plainAttachments(full), [
    { partName: "1.2", name: "scan.pdf", contentType: "application/pdf", size: 1234 },
    { partName: "1.3", name: "", contentType: "image/png", size: 10 },
    { partName: "1.4", name: "fwd.eml", contentType: "message/rfc822", size: 99 },
  ]);
  assert.deepEqual(plainAttachments({ partName: "1", contentType: "text/plain", decryptionStatus: "none", headers: {} }), []);
});

test("getFull's tree is not used for encrypted or S/MIME messages, or without a decryption status", () => {
  const pdfPart = { partName: "1.2", contentType: "application/pdf", name: "a.pdf", size: 1, headers: {} };
  const tree = (decryptionStatus, parts = [pdfPart]) => ({ partName: "1", contentType: "multipart/mixed", decryptionStatus, headers: {}, parts });
  assert.equal(plainAttachments(tree("skipped")), null);
  assert.equal(plainAttachments(tree(undefined)), null);
  assert.equal(plainAttachments(null), null);
  const opaqueSigned = { partName: "1.1", contentType: "application/pkcs7-mime; smime-type=signed-data", name: "smime.p7m", size: 9, headers: {} };
  assert.equal(plainAttachments(tree("none", [opaqueSigned])), null);
});

test("a message that is only S/MIME signed is indexed normally", async () => {
  const { sightings } = await indexWith({
    encrypted: "smime-signed",
    attachments: [at("1.2", "contract.pdf", "application/pdf")],
  });
  assert.deepEqual(sightings.map((s) => [s.filename, s.skip_reason ?? null]), [["contract.pdf", null]]);
});

test("an Account opted in to encrypted mail has its encrypted Attachments indexed normally", async () => {
  const { port, messages, sightings, summary } = await indexWith(
    { encrypted: "smime", attachments: [at("1.2", "contract.pdf", "application/pdf")] },
    { settings: { accounts: { "al@example.com/imap": { encrypted_mail: true } } } },
  );

  assert.deepEqual(messages.decrypted.length > 0, true);
  assert.deepEqual(sightings.map((s) => [s.filename, s.skip_reason ?? null]), [["contract.pdf", null]]);
  assert.equal(port.sent.filter((m) => m.op === "upload_blob").length, 1);
  assert.equal(summary.skipped, 0);
});

test("the encrypted mail opt-in is per Account: another Account's opt-in changes nothing", async () => {
  const home = { id: "account2", name: "Home", type: "pop3", identities: [{ email: "me@home.example" }] };
  const { messages, sightings } = await indexWith(
    { encrypted: "pgp", attachments: [at("1.2", "contract.pdf", "application/pdf")] },
    {
      accountList: [IMAP_ACCOUNT, home],
      settings: { accounts: { "me@home.example/pop3": { encrypted_mail: true }, "al@example.com/imap": { encrypted_mail: false } } },
    },
  );
  assert.deepEqual(messages.decrypted, []);
  assert.equal(sightings[0].skip_reason, "encrypted");
});

test("Index folder reads the settings once and applies them to every message", async () => {
  const port = fakeNativePort({ settings: { max_attachment_size: 5 } });
  const { indexer } = folderSetup(3, (i) => new TextEncoder().encode(i === 1 ? "too big" : "ok"), { port });

  const summary = await indexer.indexFolder(ALL_MAIL);

  assert.equal(port.sent.filter((m) => m.op === "get_settings").length, 1);
  assert.deepEqual(
    port.sent.filter((m) => m.op === "record_sighting").map((m) => m.skip_reason ?? null),
    [null, "too_large", null],
  );
  assert.equal(summary.skipped, 1);
});

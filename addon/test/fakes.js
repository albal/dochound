// Fakes for the add-on indexing core: Thunderbird's messages and accounts
// APIs, and a native port backed by a pretend daemon.

/**
 * A fake `messenger.messages`. `store` maps a message id to
 * `{ attachments: [{ partName, name, contentType, bytes }], encrypted? }`.
 * `encrypted` is `"smime"` or `"pgp"` for an encrypted message, or
 * `"smime-signed"` for an S/MIME message that is only signed (opaque
 * signed-data, which looks like encrypted mail but isn't). `folders` maps a
 * folder id to its MessageHeaders, which `list` hands out `pageSize` at a
 * time like Thunderbird's MessageList paging; `abortList` closes a list.
 *
 * Like Thunderbird, `listAttachments` and `getAttachmentFile` decrypt an
 * encrypted message without asking; `decrypted` records each message id they
 * decrypted, and `read` each `[id, partName]` whose bytes were fetched.
 */
export function fakeMessagesApi(store, { folders = {}, pageSize = 100 } = {}) {
  const lists = new Map();
  let nextList = 1;
  function page(remaining) {
    const messages = remaining.slice(0, pageSize);
    const rest = remaining.slice(pageSize);
    if (!rest.length) return { id: null, messages };
    const id = `list-${nextList++}`;
    lists.set(id, rest);
    return { id, messages };
  }
  const decrypted = [];
  const read = [];
  const decrypt = (id) => {
    if (["smime", "pgp"].includes(store[id].encrypted)) decrypted.push(id);
  };
  return {
    decrypted,
    read,
    /** Message lists still open; a caller that drains them leaves none. */
    openLists: lists,
    /** A MessageList of these headers, paged like `list`, as events hand them out. */
    listOf(headers) {
      return page(headers);
    },
    async getFull(id, { decrypt: wantDecrypt = true } = {}) {
      const m = store[id];
      if (wantDecrypt) decrypt(id);
      return fullMessage(m, wantDecrypt);
    },
    async list(folderId) {
      if (typeof folderId !== "string") throw new Error("list takes a folder id in Manifest V3");
      const headers = folders[folderId];
      if (!headers) throw new Error(`no folder ${folderId}`);
      return page(headers);
    },
    async continueList(id) {
      const rest = lists.get(id);
      if (!rest) throw new Error(`no message list ${id}`);
      lists.delete(id);
      return page(rest);
    },
    async abortList(id) {
      if (!lists.has(id)) throw new Error(`no message list ${id}`);
      lists.delete(id);
    },
    async listAttachments(id) {
      decrypt(id);
      return store[id].attachments.map(({ bytes, ...a }) => ({ ...a, size: bytes.length }));
    },
    async getAttachmentFile(id, partName) {
      const a = store[id].attachments.find((x) => x.partName === partName);
      if (!a) throw new Error(`no part ${partName} in message ${id}`);
      decrypt(id);
      read.push([id, partName]);
      return new File([a.bytes], a.name, { type: a.contentType });
    },
  };
}

/**
 * The MessagePart tree `messages.getFull` returns, roughly as Thunderbird
 * builds it. Without decryption an encrypted message shows only its
 * encrypted part and `decryptionStatus: "skipped"`.
 */
function fullMessage(m, decrypted) {
  const attachmentParts = () =>
    m.attachments.map((a) => ({ partName: a.partName, contentType: a.contentType, name: a.name, size: a.bytes.length, headers: {} }));
  const plain = (parts) => ({
    partName: "",
    contentType: "message/rfc822",
    headers: {},
    parts: [{ partName: "1", contentType: "multipart/mixed", headers: {}, parts: [{ partName: "1.1", contentType: "text/plain", headers: {} }, ...parts] }],
  });
  switch (m.encrypted) {
    case "smime":
      if (decrypted) return { ...plain(attachmentParts()), decryptionStatus: "success" };
      return {
        partName: "",
        contentType: "message/rfc822",
        decryptionStatus: "skipped",
        headers: {},
        parts: [{
          partName: "1",
          contentType: "application/pkcs7-mime",
          name: "smime.p7m",
          headers: { "content-type": ['application/pkcs7-mime; name="smime.p7m"; smime-type=enveloped-data'] },
        }],
      };
    case "pgp":
      if (decrypted) return { ...plain(attachmentParts()), decryptionStatus: "success" };
      return {
        partName: "",
        contentType: "message/rfc822",
        decryptionStatus: "skipped",
        headers: {},
        parts: [{
          partName: "1",
          contentType: "multipart/encrypted",
          headers: { "content-type": ['multipart/encrypted; protocol="application/pgp-encrypted"; boundary="b"'] },
          parts: [
            { partName: "1.1", contentType: "application/pgp-encrypted", headers: {} },
            { partName: "1.2", contentType: "application/octet-stream", name: "encrypted.asc", headers: {} },
          ],
        }],
      };
    case "smime-signed":
      return {
        ...plain(attachmentParts()),
        decryptionStatus: "none",
        parts: [{
          partName: "1",
          contentType: "application/pkcs7-mime",
          name: "smime.p7m",
          headers: { "content-type": ['application/pkcs7-mime; name="smime.p7m"; smime-type=signed-data'] },
          parts: plain(attachmentParts()).parts,
        }],
      };
    default:
      return { ...plain(attachmentParts()), decryptionStatus: "none" };
  }
}

/** The daemon's default Settings, as Get Settings returns them. */
export const DEFAULT_SETTINGS = Object.freeze({
  ocr_languages: ["eng"],
  text_density_threshold: 50,
  job_timeout_secs: 600,
  ocr_page_cap: 200,
  concurrency: 2,
  paused: false,
  max_attachment_size: 50 * 1024 * 1024,
  file_types_allowed: [],
  file_types_denied: [],
  accounts: {},
});

/** A fake `messenger.accounts`. `accounts` is a list of MailAccount objects. */
export function fakeAccountsApi(accounts) {
  return {
    async get(id) {
      return accounts.find((a) => a.id === id) ?? null;
    },
  };
}

/**
 * A fake native port that answers like the shim and daemon would and records
 * every message the add-on sends. A Blob becomes known to Check Blob once
 * its upload completes; `knownBlobs` lists hashes known from the start.
 * `settings` changes what Get Settings returns from the defaults. Pass
 * `overrides` to change a reply: `overrides[op](message)` returns a reply
 * body or undefined for the default.
 */
export function fakeNativePort({ knownBlobs = [], settings = {}, ...overrides } = {}) {
  const sent = [];
  const known = new Set(knownBlobs);
  const messageListeners = [];
  const disconnectListeners = [];
  const uploads = new Map();
  const port = {
    sent,
    /** Reassembled bytes of each completed upload, by hash. */
    uploads,
    postMessage(message) {
      // Native messaging carries JSON; anything else would be lost.
      const wire = JSON.parse(JSON.stringify(message));
      sent.push(wire);
      queueMicrotask(() => {
        const body = overrides[wire.op]?.(wire) ?? defaultReply(wire, uploads, known, settings);
        for (const l of messageListeners) l({ id: wire.id, ...body });
      });
    },
    onMessage: { addListener: (l) => messageListeners.push(l) },
    onDisconnect: { addListener: (l) => disconnectListeners.push(l) },
    disconnect() {
      for (const l of disconnectListeners) l(port);
    },
    /** Simulates the host going away. */
    crash(error) {
      port.error = { message: error };
      for (const l of disconnectListeners) l(port);
    },
  };
  return port;
}

function defaultReply(message, uploads, known, settings) {
  switch (message.op) {
    case "get_settings":
      return { result: "settings", ...DEFAULT_SETTINGS, ...settings };
    case "check_blob":
      return known.has(message.hash)
        ? { result: "blob_checked", known: true, job: "indexed" }
        : { result: "blob_checked", known: false, job: null };
    case "record_sighting":
      // Like the daemon: a Skipped Sighting has no hash, any other has one.
      if (!message.hash === !message.skip_reason) {
        return { result: "error", code: "bad_request", message: "a Sighting needs a hash or a skip_reason" };
      }
      return { result: "sighting_recorded", created: true };
    case "upload_blob": {
      const parts = uploads.get(message.hash + ":pending") ?? [];
      parts.push(Buffer.from(message.data, "base64"));
      if (!message.done) {
        uploads.set(message.hash + ":pending", parts);
        return { result: "chunk_stored" };
      }
      uploads.delete(message.hash + ":pending");
      uploads.set(message.hash, new Uint8Array(Buffer.concat(parts)));
      known.add(message.hash);
      return { result: "blob_uploaded", job: "queued", error: null };
    }
    case "status":
      return {
        result: "status",
        jobs: { queued: 0, extracting: 0, indexed: known.size, failed: 0 },
        paused: false,
        recent_errors: [],
        skipped: { encrypted: 0, too_large: 0, excluded_file_type: 0 },
      };
    case "remove_location":
      return { result: "location_removed", locations: 1, sightings: 0, blobs: 0 };
    case "reconcile_message":
      return { result: "location_removed", locations: 0, sightings: 0, blobs: 0 };
    case "move_location":
      return { result: "location_moved", sightings: 1 };
    case "reconcile_folder":
      if (message.more) return { result: "reconcile_continues", session: message.session ?? 1 };
      return { result: "folder_reconciled", locations: 0, sightings: 0, blobs: 0, skipped: [], has_more_skipped: false };
    case "text_search":
      return { result: "search_results", results: [], has_more: false };
    default:
      return { result: "error", code: "bad_request", message: `unknown op ${message.op}` };
  }
}

/**
 * A fake mail profile for Open Message: Thunderbird's `accounts.list`,
 * `folders.query`, `messages.query`/`continueList` and `messageDisplay.open`
 * over `accounts`, each `{ ...MailAccount, folders: [{ path, messages }] }`
 * where `messages` are MessageHeaders without `id` or `folder` (they are
 * filled in). A message may list `attachments` ({ partName, name,
 * contentType, bytes }) for `messages.getAttachmentFile`. Query results come
 * `pageSize` at a time. `opened` records the MessageHeader of each message
 * opened.
 */
export function fakeMailProfile(accounts, { pageSize = 2 } = {}) {
  let nextId = 1;
  const all = [];
  const folderList = [];
  for (const account of accounts) {
    for (const f of account.folders) {
      const folder = { id: `${account.id}:/${f.path}`, accountId: account.id, path: f.path, name: f.path };
      folderList.push(folder);
      for (const m of f.messages) all.push({ ...m, id: nextId++, folder });
    }
  }
  const lists = new Map();
  let nextList = 1;
  function page(remaining) {
    const messages = remaining.slice(0, pageSize);
    const rest = remaining.slice(pageSize);
    if (!rest.length) return { id: null, messages };
    const id = `query-${nextList++}`;
    lists.set(id, rest);
    return { id, messages };
  }
  const oneOf = (wanted, value) => wanted === undefined || [wanted].flat().includes(value);
  const seconds = (d) => Math.floor(new Date(d).getTime() / 1000) * 1000;
  const address = (s) => (/<([^>]+)>/.exec(s)?.[1] ?? s).trim().toLowerCase();
  const opened = [];
  const queries = [];

  return {
    opened,
    queries,
    accounts: {
      async list() {
        return accounts.map(({ folders, ...a }) => a);
      },
    },
    folders: {
      async query({ accountId, path } = {}) {
        // Thunderbird matches a string path loosely, so callers must check.
        return folderList.filter((f) => oneOf(accountId, f.accountId) && (path === undefined || f.path.includes(path)));
      },
    },
    messages: {
      async query(q = {}) {
        queries.push(q);
        const hits = all.filter(
          (m) =>
            oneOf(q.folderId, m.folder.id) &&
            oneOf(q.accountId, m.folder.accountId) &&
            (q.headerMessageId === undefined || m.headerMessageId === q.headerMessageId) &&
            (q.author === undefined || address(m.author) === address(q.author)) &&
            (q.fromDate === undefined || seconds(m.date) >= q.fromDate.getTime()) &&
            (q.toDate === undefined || seconds(m.date) <= q.toDate.getTime()),
        );
        return page(hits);
      },
      async continueList(id) {
        const rest = lists.get(id);
        if (!rest) throw new Error(`no message list ${id}`);
        lists.delete(id);
        return page(rest);
      },
      async getAttachmentFile(id, partName) {
        const a = all.find((m) => m.id === id)?.attachments?.find((x) => x.partName === partName);
        if (!a) throw new Error(`no part ${partName} in message ${id}`);
        return new File([a.bytes], a.name, { type: a.contentType });
      },
    },
    messageDisplay: {
      async open(options) {
        const keys = ["messageId", "headerMessageId", "file"].filter((k) => options[k] !== undefined);
        if (keys.length !== 1) throw new Error("exactly one of messageId, headerMessageId or file");
        const message = all.find((m) => m.id === options.messageId);
        if (!message) throw new Error(`unknown message ${options.messageId}`);
        opened.push(message);
        return { id: 1, type: "messageDisplay" };
      },
    },
  };
}

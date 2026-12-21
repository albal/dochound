// The add-on indexing core. Given a message or a folder, it decides whether
// to skip each Attachment (./skips.js), hashes the rest, records a Sighting
// for each, and sends the bytes as a Blob only when the daemon doesn't
// already know the Blob (ADR-0001). A skipped Attachment is recorded as a
// Skipped Sighting and its bytes are never read.
//
// It also keeps the Index in step with the mail: a deleted message loses its
// Location, a moved one has its Location moved, and indexing a folder ends
// with Reconcile folder, which removes the Locations of messages no longer in
// it. Indexing a message again re-decides every skip under the current
// settings and ends with Reconcile message, so Sightings for parts the
// message no longer has (such as the encrypted placeholder after an opt-in)
// go.
//
// It depends only on injected interfaces, so tests can fake them:
// - `messages`: `getFull(id, {decrypt})`, `listAttachments(id)`,
//   `getAttachmentFile(id, partName)`, `list(folderId)`, `continueList(listId)`
// - `accounts`: `get(accountId)`
// - `daemon`: `request(body)` from ./daemon-client.js

import { sha256Hex, toBase64 } from "./bytes.js";
import { DaemonError } from "./daemon-client.js";
import { messageIdOf } from "./message-id.js";
import { encryptedPart, fileTypeOf, skipReason } from "./skips.js";

/** Raw bytes per Upload Blob chunk (about 683 KB once base64-encoded). */
export const CHUNK_SIZE = 512 * 1024;

/** Most bytes of Message-IDs (as JSON) in one Reconcile folder batch. */
export const RECONCILE_BATCH_BYTES = 1024 * 1024;

/**
 * The Account key: the default identity's email address plus the account
 * type, such as `al@example.com/imap`. Thunderbird's add-on API exposes no
 * server host. An account without an identity (Local Folders, feeds) falls
 * back to its name.
 */
export function accountKey(account) {
  const email = account.identities?.[0]?.email?.trim();
  const who = email || account.name.trim();
  return `${who.toLowerCase()}/${account.type}`;
}

/**
 * Every MessageHeader in a Thunderbird MessageList, following its
 * continuation pages until the list is drained. Page sizes vary, so never
 * rely on them.
 */
export async function* allMessages(messages, list) {
  let page = list;
  for (;;) {
    yield* page.messages;
    if (!page.id) return;
    page = await messages.continueList(page.id);
  }
}

/**
 * Sends a Blob's bytes as Upload Blob chunks, one at a time: each waits until
 * the shim has stored the previous one. Returns the daemon's reply to the
 * last chunk, normally `{job: "queued"}`. With `forceOcr` the daemon
 * re-extracts the Blob with forced OCR. With `embedOnly` it only makes the
 * image's embedding from the current model and replies `{queued}`
 * (ADR-0003).
 */
export async function uploadBlob(daemon, hash, mime, bytes, { forceOcr, embedOnly } = {}) {
  for (let offset = 0; ; offset += CHUNK_SIZE) {
    const chunk = bytes.subarray(offset, offset + CHUNK_SIZE);
    const done = offset + CHUNK_SIZE >= bytes.length;
    const body = { op: "upload_blob", hash, mime, offset, data: toBase64(chunk), done };
    if (forceOcr !== undefined) body.force_ocr = forceOcr;
    if (embedOnly) body.embed_only = true;
    const reply = await daemon.request(body);
    if (done) return reply;
  }
}

const SMIME_TYPES = new Set(["application/pkcs7-mime", "application/x-pkcs7-mime"]);

/**
 * The Attachments of a message from the MessagePart tree that
 * `messages.getFull(id, {decrypt: false})` returned, as
 * `messages.listAttachments` would list them: each part Thunderbird marked
 * as an attachment (it has a `name`), without looking inside one, such as
 * an attached message. Each call to getFull or listAttachments reads and
 * parses the whole message, with the same parser marking attachments the
 * same way, so this saves a second parse of every message.
 *
 * Null, so the caller asks listAttachments, unless Thunderbird says the
 * message has nothing encrypted (`decryptionStatus` "none") and no part is
 * S/MIME: an opaque-signed message keeps its Attachments inside an
 * `smime.p7m` part that only listAttachments unwraps.
 * @returns {{partName: string, name: string, contentType: string, size: number}[]|null}
 */
export function plainAttachments(full) {
  if (full?.decryptionStatus !== "none") return null;
  const found = [];
  let smime = false;
  const walk = (part) => {
    const type = (part.contentType ?? "").split(";")[0].trim().toLowerCase();
    if (SMIME_TYPES.has(type)) smime = true;
    if ("name" in part) {
      found.push({ partName: part.partName, name: part.name, contentType: part.contentType, size: part.size });
      return;
    }
    for (const child of part.parts ?? []) walk(child);
  };
  walk(full);
  return smime ? null : found;
}

/** True when the native host has gone, so carrying on is pointless. */
export function isUnavailable(e) {
  return e instanceof DaemonError && e.code === "unavailable";
}

export function createIndexer({ messages, accounts, daemon }) {
  const accountCache = new Map();

  async function accountFor(accountId) {
    if (!accountCache.has(accountId)) {
      const account = await accounts.get(accountId);
      if (!account) throw new Error(`unknown account ${accountId}`);
      accountCache.set(accountId, { key: accountKey(account), id_hint: account.id });
    }
    return accountCache.get(accountId);
  }

  /** The daemon's Settings, which hold the skip settings and opt-ins. */
  async function currentSettings() {
    const { result, ...settings } = await daemon.request({ op: "get_settings" });
    return settings;
  }

  /**
   * Tells the daemon which parts of a message in a folder have Sightings
   * now, so its Sightings for any other part lose that folder.
   */
  function reconcileMessage(account, message_id, folder, partNames) {
    return daemon.request({ op: "reconcile_message", account, message_id, folder: folder.path, part_names: partNames });
  }

  async function indexMessage(header, settings) {
    const account = await accountFor(header.folder.accountId);
    const { message_id, synthetic } = await messageIdOf(header);
    const summary = { sightings: 0, skipped: 0, uploaded: 0, indexed: 0, failed: [] };
    const sighting = (attachment) => ({
      op: "record_sighting",
      account,
      message_id,
      synthetic,
      part_name: attachment.partName,
      filename: attachment.name,
      subject: header.subject ?? "",
      author: header.author ?? "",
      date: new Date(header.date).getTime(),
      // The folder path, not its id: an id changes when the folder is renamed.
      folder: header.folder.path,
    });
    const recordSkip = async (attachment, reason) => {
      await daemon.request({ ...sighting(attachment), skip_reason: reason });
      summary.sightings++;
      summary.skipped++;
    };

    // Listing or reading the Attachments of an encrypted message decrypts it,
    // so look first without decrypting. Unless the Account opted in, the
    // whole message is one Skipped Sighting for its encrypted part: even the
    // Attachments' names are encrypted.
    const full = await messages.getFull(header.id, { decrypt: false });
    const encrypted = encryptedPart(full);
    if (encrypted) {
      const part = { partName: encrypted.partName, name: encrypted.name || "encrypted message", contentType: encrypted.contentType };
      const reason = skipReason({ attachment: part, encrypted: true, account: account.key }, settings);
      if (reason) {
        await recordSkip(part, reason);
        await reconcileMessage(account, message_id, header.folder, [part.partName]);
        return summary;
      }
    }

    // The tree getFull already parsed lists the Attachments of a plain
    // message, so most messages are read once, not twice; others are listed
    // by Thunderbird, which unwraps or decrypts them.
    const listed = plainAttachments(full) ?? (await messages.listAttachments(header.id));
    const attachments = listed.filter((a) => fileTypeOf(a));
    for (const attachment of attachments) {
      try {
        const reason = skipReason({ attachment, encrypted: !!encrypted, account: account.key }, settings);
        if (reason) {
          await recordSkip(attachment, reason);
          continue;
        }
        const file = await messages.getAttachmentFile(header.id, attachment.partName);
        const bytes = new Uint8Array(await file.arrayBuffer());
        const hash = await sha256Hex(bytes);
        const { known } = await daemon.request({ op: "check_blob", hash });
        await daemon.request({ ...sighting(attachment), hash });
        summary.sightings++;
        if (!known) {
          summary.uploaded++;
          // The daemon queues a Job; its outcome shows in Status.
          await uploadBlob(daemon, hash, attachment.contentType, bytes);
        }
        summary.indexed++;
      } catch (e) {
        if (isUnavailable(e)) throw e;
        summary.failed.push({ filename: attachment.name, error: e.message });
      }
    }
    // An Attachment that failed is still part of the message, so it is named too.
    await reconcileMessage(account, message_id, header.folder, attachments.map((a) => a.partName));
    return summary;
  }

  /**
   * Indexes every message in a MessageList (such as the selected messages),
   * draining all its pages. A message that fails is reported under its
   * Message-ID and the rest carry on; losing the native host stops the run.
   * Pass the daemon's `settings` when the caller has already read them;
   * otherwise they are read once, when there is a message to index.
   * `onProgress`, if given, is called with the running totals after each
   * message, indexed or failed.
   */
  async function indexList(list, { settings = null, messageIds, onProgress } = {}) {
    const total = { messages: 0, sightings: 0, skipped: 0, uploaded: 0, indexed: 0, failed: [] };
    for await (const header of allMessages(messages, list)) {
      total.messages++;
      // Collected before indexing: a message that fails is still in the folder.
      messageIds?.push((await messageIdOf(header)).message_id);
      try {
        // Read once per run, when there is a message to index.
        settings ??= await currentSettings();
        const summary = await indexMessage(header, settings);
        total.sightings += summary.sightings;
        total.skipped += summary.skipped;
        total.uploaded += summary.uploaded;
        total.indexed += summary.indexed;
        total.failed.push(...summary.failed);
      } catch (e) {
        if (isUnavailable(e)) throw e;
        total.failed.push({ filename: header.headerMessageId, error: e.message });
      }
      onProgress?.(total);
    }
    return total;
  }

  /**
   * Reconcile folder: sends every Message-ID now in the folder, in batches
   * of at most RECONCILE_BATCH_BYTES, and returns the daemon's final reply.
   */
  async function reconcileFolder(folder, messageIds) {
    const account = await accountFor(folder.accountId);
    const base = { op: "reconcile_folder", account, folder: folder.path };
    let session;
    let batch = [];
    let size = 2;
    const send = async (more) => {
      const body = { ...base, message_ids: batch, more };
      if (session !== undefined) body.session = session;
      const reply = await daemon.request(body);
      if (more) session = reply.session;
      batch = [];
      size = 2;
      return reply;
    };
    for (const id of messageIds) {
      const bytes = JSON.stringify(id).length + 1;
      if (batch.length && size + bytes > RECONCILE_BATCH_BYTES) await send(true);
      batch.push(id);
      size += bytes;
    }
    return send(false);
  }

  /** For each pair of a message's header before and after an event, in order. */
  async function* pairs(before, after) {
    const later = allMessages(messages, after);
    for await (const header of allMessages(messages, before)) {
      const next = await later.next();
      if (next.done) return;
      yield [header, next.value];
    }
  }

  /** Runs `action` on each message, collecting failures; losing the native host stops the run. */
  async function eachMessage(items, action) {
    const total = { messages: 0, failed: [] };
    for await (const item of items) {
      total.messages++;
      try {
        await action(item);
      } catch (e) {
        if (isUnavailable(e)) throw e;
        const header = Array.isArray(item) ? item[0] : item;
        total.failed.push({ filename: header.headerMessageId, error: e.message });
      }
    }
    return total;
  }

  async function removeLocation(header) {
    const account = await accountFor(header.folder.accountId);
    const { message_id } = await messageIdOf(header);
    await daemon.request({ op: "remove_location", account, message_id, folder: header.folder.path });
  }

  return {
    indexList,

    /**
     * Index folder, which is also its Re-index: indexes every message in a
     * MailFolder (from the folder pane menu), paging through the whole
     * folder, then reconciles the folder with every Message-ID in it, so
     * messages deleted or moved while Thunderbird was closed lose their
     * Location. Every Skipped Sighting is decided again under the current
     * settings as its message is indexed. Subfolders are not included. A
     * run stopped by losing the native host does not reconcile.
     * @returns {Promise<{messages: number, sightings: number, skipped: number,
     *   uploaded: number, indexed: number, failed: {filename: string, error: string}[],
     *   removed: {locations: number, sightings: number, blobs: number},
     *   stillSkipped: {encrypted: number, too_large: number, excluded_file_type: number},
     *   listedEmpty: boolean}>}
     *   `removed` is what Reconcile folder removed; `listedEmpty` is true when
     *   the folder listed no messages although the Index has Locations in it
     *   (an IMAP folder not synced yet), so the daemon removed nothing;
     *   `stillSkipped` counts the folder's Skipped Sightings left afterwards,
     *   as far as the reply lists them.
     * `onProgress` is as for `indexList`.
     */
    async indexFolder(folder, { onProgress } = {}) {
      const messageIds = [];
      const total = await indexList(await messages.list(folder.id), { messageIds, onProgress });
      const reply = await reconcileFolder(folder, messageIds);
      total.removed = { locations: reply.locations, sightings: reply.sightings, blobs: reply.blobs };
      total.listedEmpty = Boolean(reply.listed_empty);
      total.stillSkipped = { encrypted: 0, too_large: 0, excluded_file_type: 0 };
      for (const s of reply.skipped ?? []) total.stillSkipped[s.skip_reason]++;
      return total;
    },

    /**
     * For `messages.onDeleted` (a permanent delete): each message in the
     * MessageList loses its folder as a Location.
     * @returns {Promise<{messages: number, failed: {filename: string, error: string}[]}>}
     */
    async removeMessages(list) {
      return eachMessage(allMessages(messages, list), removeLocation);
    },

    /**
     * For `messages.onMoved`: the MessageLists before and after the move,
     * paired by position. Each message's Location moves with it, without
     * reading the message again. A move into Trash is how Thunderbird
     * deletes, so the message loses its Location instead.
     * @returns {Promise<{messages: number, failed: {filename: string, error: string}[]}>}
     */
    async moveMessages(before, after) {
      return eachMessage(pairs(before, after), async ([from, to]) => {
        if (to.folder.specialUse?.includes("trash")) return removeLocation(from);
        const account = await accountFor(from.folder.accountId);
        const { message_id } = await messageIdOf(from);
        const body = { op: "move_location", account, message_id, folder: from.folder.path, to_folder: to.folder.path };
        if (to.folder.accountId !== from.folder.accountId) body.to_account = await accountFor(to.folder.accountId);
        await daemon.request(body);
      });
    },

    /**
     * Indexes the Attachments of one message (a Thunderbird MessageHeader)
     * under the daemon's current settings. An Attachment that is skipped
     * (encrypted, too large, excluded file type) is recorded as a Skipped
     * Sighting without reading its bytes. For each other Attachment it
     * hashes the bytes, asks Check Blob, records the Sighting, and sends the
     * bytes only when the daemon doesn't know the Blob.
     * @returns {Promise<{sightings: number, skipped: number, uploaded: number,
     *   indexed: number, failed: {filename: string, error: string}[]}>}
     *   `sightings` counts every Sighting recorded, `skipped` the Skipped
     *   Sightings among them; `uploaded` counts Attachments whose bytes were
     *   sent; `indexed` those whose Blob is now known to the daemon (in any
     *   Job state, failed included), whether sent or already there. A Job that
     *   fails later shows in Status, not here.
     */
    async indexMessage(header) {
      return indexMessage(header, await currentSettings());
    },
  };
}

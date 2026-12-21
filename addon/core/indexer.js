// The add-on indexing core. Given a message or a folder, it decides whether
// to skip each Attachment (./skips.js), hashes the rest, records a Sighting
// for each, and sends the bytes as a Blob only when the daemon doesn't
// already know the Blob (ADR-0001). A skipped Attachment is recorded as a
// Skipped Sighting and its bytes are never read.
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

/** True when the native host has gone, so carrying on is pointless. */
function isUnavailable(e) {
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
    const encrypted = encryptedPart(await messages.getFull(header.id, { decrypt: false }));
    if (encrypted) {
      const part = { partName: encrypted.partName, name: encrypted.name || "encrypted message", contentType: encrypted.contentType };
      const reason = skipReason({ attachment: part, encrypted: true, account: account.key }, settings);
      if (reason) {
        await recordSkip(part, reason);
        return summary;
      }
    }

    const attachments = (await messages.listAttachments(header.id)).filter((a) => fileTypeOf(a));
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
    return summary;
  }

  /**
   * Indexes every message in a MessageList (such as the selected messages),
   * draining all its pages. A message that fails is reported under its
   * Message-ID and the rest carry on; losing the native host stops the run.
   * Pass the daemon's `settings` when the caller has already read them;
   * otherwise they are read once, when there is a message to index.
   */
  async function indexList(list, { settings = null } = {}) {
    const total = { messages: 0, sightings: 0, skipped: 0, uploaded: 0, indexed: 0, failed: [] };
    for await (const header of allMessages(messages, list)) {
      total.messages++;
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
    }
    return total;
  }

  return {
    indexList,

    /**
     * Index folder: indexes every message in a MailFolder (from the folder
     * pane menu), paging through the whole folder. Subfolders are not included.
     * @returns {Promise<{messages: number, sightings: number, skipped: number,
     *   uploaded: number, indexed: number, failed: {filename: string, error: string}[]}>}
     */
    async indexFolder(folder) {
      return indexList(await messages.list(folder.id));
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
     *   sent; `indexed` those whose Blob is now known to the daemon (queued,
     *   extracting or indexed), whether sent or already there. A Job that
     *   fails later shows in Status, not here.
     */
    async indexMessage(header) {
      return indexMessage(header, await currentSettings());
    },
  };
}

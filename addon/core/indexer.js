// The add-on indexing core. Given a message or a folder, it hashes each
// Attachment, records a Sighting for it, and sends the bytes as a Blob only
// when the daemon doesn't already know the Blob (ADR-0001).
//
// It depends only on injected interfaces, so tests can fake them:
// - `messages`: `listAttachments(id)`, `getAttachmentFile(id, partName)`,
//   `list(folderId)`, `continueList(listId)`
// - `accounts`: `get(accountId)`
// - `daemon`: `request(body)` from ./daemon-client.js

import { sha256Hex, toBase64 } from "./bytes.js";
import { DaemonError } from "./daemon-client.js";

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

// The types the daemon can extract: PDFs, and images it OCRs. Matched by MIME
// type or, since mailers often send application/octet-stream, by extension.
// TODO(#6): apply the file-type allow and deny settings on top of this.
const SUPPORTED_TYPES = new Set(["application/pdf", "image/png", "image/jpeg", "image/webp", "image/tiff"]);
const SUPPORTED_EXTENSIONS = /\.(pdf|png|jpe?g|webp|tiff?)$/i;

function isSupported(attachment) {
  const type = (attachment.contentType ?? "").split(";")[0].trim().toLowerCase();
  return SUPPORTED_TYPES.has(type) || SUPPORTED_EXTENSIONS.test(attachment.name ?? "");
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
 * re-extracts the Blob with forced OCR.
 */
export async function uploadBlob(daemon, hash, mime, bytes, { forceOcr } = {}) {
  for (let offset = 0; ; offset += CHUNK_SIZE) {
    const chunk = bytes.subarray(offset, offset + CHUNK_SIZE);
    const done = offset + CHUNK_SIZE >= bytes.length;
    const body = { op: "upload_blob", hash, mime, offset, data: toBase64(chunk), done };
    if (forceOcr !== undefined) body.force_ocr = forceOcr;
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

  async function indexMessage(header) {
    const account = await accountFor(header.folder.accountId);
    const attachments = (await messages.listAttachments(header.id)).filter(isSupported);
    const summary = { sightings: 0, uploaded: 0, indexed: 0, failed: [] };

    for (const attachment of attachments) {
      try {
        const file = await messages.getAttachmentFile(header.id, attachment.partName);
        const bytes = new Uint8Array(await file.arrayBuffer());
        const hash = await sha256Hex(bytes);
        const { known } = await daemon.request({ op: "check_blob", hash });
        await daemon.request({
          op: "record_sighting",
          account,
          // TODO(#8): Synthetic Message-ID when Thunderbird made one up ("md5:…").
          message_id: header.headerMessageId,
          synthetic: false,
          part_name: attachment.partName,
          hash,
          filename: attachment.name,
          subject: header.subject ?? "",
          author: header.author ?? "",
          date: new Date(header.date).getTime(),
          // The folder path, not its id: an id changes when the folder is renamed.
          folder: header.folder.path,
        });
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
   */
  async function indexList(list) {
    const total = { messages: 0, sightings: 0, uploaded: 0, indexed: 0, failed: [] };
    for await (const header of allMessages(messages, list)) {
      total.messages++;
      try {
        const summary = await indexMessage(header);
        total.sightings += summary.sightings;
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
     * @returns {Promise<{messages: number, sightings: number, uploaded: number,
     *   indexed: number, failed: {filename: string, error: string}[]}>}
     */
    async indexFolder(folder) {
      return indexList(await messages.list(folder.id));
    },

    /**
     * Indexes the Attachments of one message (a Thunderbird MessageHeader).
     * For each Attachment it hashes the bytes, asks Check Blob, records the
     * Sighting, and sends the bytes only when the daemon doesn't know the Blob.
     * @returns {Promise<{sightings: number, uploaded: number, indexed: number,
     *   failed: {filename: string, error: string}[]}>} `uploaded` counts
     *   Attachments whose bytes were sent; `indexed` those whose Blob is now
     *   known to the daemon (queued, extracting or indexed), whether sent or
     *   already there. A Job that fails later shows in Status, not here.
     */
    indexMessage,
  };
}

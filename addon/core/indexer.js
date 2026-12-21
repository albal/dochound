// The add-on indexing core. Given a message, it records a Sighting for each
// Attachment and uploads the Attachment's bytes as a Blob.
//
// It depends only on injected interfaces, so tests can fake them:
// - `messages`: `listAttachments(id)`, `getAttachmentFile(id, partName)`
// - `accounts`: `get(accountId)`
// - `daemon`: `request(body)` from ./daemon-client.js

import { sha256Hex, toBase64 } from "./bytes.js";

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

  async function upload(hash, mime, bytes) {
    // One chunk at a time: each waits until the shim has stored the previous one.
    for (let offset = 0; ; offset += CHUNK_SIZE) {
      const chunk = bytes.subarray(offset, offset + CHUNK_SIZE);
      const done = offset + CHUNK_SIZE >= bytes.length;
      const reply = await daemon.request({ op: "upload_blob", hash, mime, offset, data: toBase64(chunk), done });
      if (done) return reply;
    }
  }

  return {
    /**
     * Indexes the Attachments of one message (a Thunderbird MessageHeader).
     * @returns {Promise<{sightings: number, indexed: number, failed: {filename: string, error: string}[]}>}
     */
    async indexMessage(header) {
      const account = await accountFor(header.folder.accountId);
      const attachments = (await messages.listAttachments(header.id)).filter(isSupported);
      const summary = { sightings: 0, indexed: 0, failed: [] };

      for (const attachment of attachments) {
        try {
          const file = await messages.getAttachmentFile(header.id, attachment.partName);
          const bytes = new Uint8Array(await file.arrayBuffer());
          const hash = await sha256Hex(bytes);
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
            folder: header.folder.path,
          });
          summary.sightings++;
          // TODO(#4): ask Check Blob first and skip the upload for a known Blob.
          const reply = await upload(hash, attachment.contentType, bytes);
          if (reply.job === "failed") throw new Error(reply.error ?? "extraction failed");
          summary.indexed++;
        } catch (e) {
          summary.failed.push({ filename: attachment.name, error: e.message });
        }
      }
      return summary;
    },
  };
}

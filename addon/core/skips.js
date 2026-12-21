// Which Attachments DocHound deliberately does not index, and why. A
// skipped Attachment becomes a Skipped Sighting with its reason, and its
// bytes are never read or sent.
//
// Everything here is pure: given an Attachment, whether its message is
// encrypted, its Account key and the daemon's Settings, `skipReason` gives
// the same answer every time, so a Re-index can ask again under new
// settings.

/** Skip reasons, as Record Sighting's `skip_reason` spells them. */
export const SKIP = Object.freeze({
  ENCRYPTED: "encrypted",
  TOO_LARGE: "too_large",
  EXCLUDED_FILE_TYPE: "excluded_file_type",
});

// The types the daemon can extract: PDFs, and images it OCRs, by their
// canonical extension. Other spellings of the same type map onto these.
const EXTENSION_ALIASES = { pdf: "pdf", png: "png", jpg: "jpg", jpeg: "jpg", webp: "webp", tif: "tiff", tiff: "tiff" };
const MIME_TYPES = {
  "application/pdf": "pdf",
  "image/png": "png",
  "image/jpeg": "jpg",
  "image/webp": "webp",
  "image/tiff": "tiff",
};

/** The extensions DocHound can extract, for the settings page. */
export const EXTRACTABLE_TYPES = Object.freeze(["pdf", "png", "jpg", "webp", "tiff"]);

/** An extension in its canonical spelling: `JPEG` and `jpg` are both `jpg`. */
export function canonicalType(extension) {
  const ext = String(extension).trim().toLowerCase().replace(/^\./, "");
  return EXTENSION_ALIASES[ext] ?? ext;
}

/**
 * The file type of an Attachment DocHound can extract, as a canonical
 * extension (`pdf`, `png`, `jpg`, `webp`, `tiff`), or null for any other.
 * Judged by the filename's extension, or by the MIME type when the name has
 * no known extension (mailers often send `application/octet-stream`).
 */
export function fileTypeOf(attachment) {
  const ext = /\.([^.]+)$/.exec(attachment.name ?? "")?.[1]?.toLowerCase();
  if (ext && EXTENSION_ALIASES[ext]) return EXTENSION_ALIASES[ext];
  const mime = (attachment.contentType ?? "").split(";")[0].trim().toLowerCase();
  return MIME_TYPES[mime] ?? null;
}

/**
 * Why an Attachment is skipped under `settings` (the daemon's Settings), or
 * null to index it. `attachment` is `{name, contentType, size}`;
 * `encrypted` says its message is S/MIME or PGP encrypted; `account` is the
 * Account key. Reasons are checked in this order: encrypted, excluded file
 * type, too large. An Attachment of a type DocHound can't extract at all is
 * not a Sighting, so callers filter those out with `fileTypeOf` first.
 */
export function skipReason({ attachment, encrypted = false, account }, settings) {
  if (encrypted && !settings.accounts?.[account]?.encrypted_mail) return SKIP.ENCRYPTED;
  const type = fileTypeOf(attachment);
  if (type) {
    const allowed = (settings.file_types_allowed ?? []).map(canonicalType);
    const denied = (settings.file_types_denied ?? []).map(canonicalType);
    if ((allowed.length && !allowed.includes(type)) || denied.includes(type)) return SKIP.EXCLUDED_FILE_TYPE;
  }
  if (settings.max_attachment_size != null && attachment.size > settings.max_attachment_size) return SKIP.TOO_LARGE;
  return null;
}

/**
 * The encrypted part of a message, from `messages.getFull(id, {decrypt:
 * false})`, or null if the message is not encrypted. Thunderbird reports
 * `decryptionStatus: "skipped"` when it has encrypted parts it did not
 * decrypt; the part itself is found by its content type, as Thunderbird's
 * MimeTree does: `multipart/encrypted` (PGP/MIME) or S/MIME
 * `application/pkcs7-mime` that is not merely signed.
 *
 * Inline PGP (`-----BEGIN PGP MESSAGE-----` in a text body) is not
 * detected, by Thunderbird or here: such a message is indexed as plain.
 */
export function encryptedPart(full) {
  const found = findEncrypted(full);
  if (found) return found;
  return full?.decryptionStatus === "skipped" ? { partName: full.partName || "1", contentType: full.contentType } : null;
}

function findEncrypted(part) {
  if (!part) return null;
  if (isEncryptedPart(part)) return part;
  for (const child of part.parts ?? []) {
    const found = findEncrypted(child);
    if (found) return found;
  }
  return null;
}

function isEncryptedPart(part) {
  const type = (part.contentType ?? "").split(";")[0].trim().toLowerCase();
  if (type === "multipart/encrypted") return true;
  if (type !== "application/pkcs7-mime" && type !== "application/x-pkcs7-mime") return false;
  const header = [part.headers?.["content-type"] ?? []].flat().join(";") || part.contentType;
  const smimeType = /smime-type\s*=\s*"?([\w-]+)/i.exec(header)?.[1]?.toLowerCase();
  return smimeType !== "signed-data" && smimeType !== "certs-only";
}

const MiB = 1024 * 1024;

/**
 * The Settings update for the skip settings form, from its field values
 * (strings): the size limit in MB, and allowed and denied file types as
 * extensions separated by commas or spaces. Throws an Error naming the
 * field that is wrong.
 */
export function skipSettingsUpdate({ maxSizeMb, allowed, denied }) {
  const mb = Number(String(maxSizeMb).trim());
  if (!String(maxSizeMb).trim() || !Number.isFinite(mb) || mb <= 0) {
    throw new Error("The size limit must be a number of MB above 0");
  }
  return {
    max_attachment_size: Math.max(1, Math.round(mb * MiB)),
    file_types_allowed: typeList(allowed),
    file_types_denied: typeList(denied),
  };
}

function typeList(text) {
  const types = [];
  for (const word of String(text ?? "").split(/[\s,]+/).filter(Boolean)) {
    const type = canonicalType(word);
    if (!/^[a-z0-9]{1,16}$/.test(type)) throw new Error(`"${word}" is not a file extension, such as pdf`);
    if (!types.includes(type)) types.push(type);
  }
  return types;
}

/** The Settings update that opts one Account in to (or out of) encrypted mail. */
export function encryptedMailUpdate(accountKey, on) {
  return { accounts: { [accountKey]: { encrypted_mail: on } } };
}

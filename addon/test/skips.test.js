// The skip decision on its own: a pure function a Re-index can call again
// under the current settings.

import { test } from "node:test";
import assert from "node:assert/strict";

import { encryptedMailUpdate, encryptedPart, fileTypeOf, skipReason, skipSettingsUpdate } from "../core/skips.js";
import { DEFAULT_SETTINGS } from "./fakes.js";

const WORK = "al@example.com/imap";
const scan = { name: "scan.pdf", contentType: "application/pdf", size: 2_000_000 };
const settings = (s = {}) => ({ ...DEFAULT_SETTINGS, ...s });

test("an Attachment within every setting is not skipped", () => {
  assert.equal(skipReason({ attachment: scan, account: WORK }, settings()), null);
});

test("the same Attachment is decided again under changed settings", () => {
  const tight = settings({ max_attachment_size: 1_000_000 });
  assert.equal(skipReason({ attachment: scan, account: WORK }, tight), "too_large");
  assert.equal(skipReason({ attachment: scan, account: WORK }, settings({ max_attachment_size: 3_000_000 })), null);
});

test("encrypted comes first, then excluded file type, then too large", () => {
  const strict = settings({ max_attachment_size: 1, file_types_denied: ["pdf"] });
  assert.equal(skipReason({ attachment: scan, encrypted: true, account: WORK }, strict), "encrypted");
  assert.equal(skipReason({ attachment: scan, account: WORK }, strict), "excluded_file_type");
  assert.equal(skipReason({ attachment: scan, account: WORK }, settings({ max_attachment_size: 1 })), "too_large");
});

test("an opted-in Account's encrypted Attachment is judged on size and type only", () => {
  const optedIn = settings({ accounts: { [WORK]: { encrypted_mail: true } }, max_attachment_size: 1 });
  assert.equal(skipReason({ attachment: scan, encrypted: true, account: WORK }, optedIn), "too_large");
  assert.equal(skipReason({ attachment: scan, encrypted: true, account: "other@x/imap" }, optedIn), "encrypted");
});

test("a deny list beats an allow list, and TIFF matches under either spelling", () => {
  const tif = { name: "fax.TIF", contentType: "image/tiff", size: 1 };
  assert.equal(skipReason({ attachment: tif, account: WORK }, settings({ file_types_allowed: ["tiff"], file_types_denied: ["tif"] })), "excluded_file_type");
  assert.equal(skipReason({ attachment: tif, account: WORK }, settings({ file_types_allowed: ["tif"] })), null);
});

test("file types come from the extension, else the MIME type, and only for types DocHound extracts", () => {
  assert.equal(fileTypeOf({ name: "Statement.PDF", contentType: "application/octet-stream" }), "pdf");
  assert.equal(fileTypeOf({ name: "photo", contentType: "image/jpeg; name=photo" }), "jpg");
  assert.equal(fileTypeOf({ name: "IMG.jpeg", contentType: "application/octet-stream" }), "jpg");
  assert.equal(fileTypeOf({ name: "notes.txt", contentType: "text/plain" }), null);
  assert.equal(fileTypeOf({ name: "logo.svg", contentType: "image/svg+xml" }), null);
});

test("a message is encrypted when Thunderbird skipped decrypting it, and signed-only S/MIME is not", () => {
  assert.equal(encryptedPart({ partName: "", contentType: "message/rfc822", decryptionStatus: "none", parts: [] }), null);
  assert.equal(
    encryptedPart({
      decryptionStatus: "none",
      parts: [{ partName: "1", contentType: "application/pkcs7-mime", headers: { "content-type": ["application/pkcs7-mime; smime-type=signed-data"] } }],
    }),
    null,
  );
  assert.equal(
    encryptedPart({
      decryptionStatus: "skipped",
      parts: [{ partName: "1", contentType: "application/x-pkcs7-mime", headers: { "content-type": ["application/x-pkcs7-mime; smime-type=enveloped-data"] } }],
    }).partName,
    "1",
  );
  // No encrypted part found, but Thunderbird says it skipped one.
  assert.equal(encryptedPart({ partName: "", contentType: "message/rfc822", decryptionStatus: "skipped", parts: [] }).partName, "1");
});

// The settings form in the search tab.

test("the skip settings form becomes a Settings update: MB to bytes, lists of extensions", () => {
  assert.deepEqual(skipSettingsUpdate({ maxSizeMb: "25", allowed: "", denied: " .TIF, jpeg  png" }), {
    max_attachment_size: 25 * 1024 * 1024,
    file_types_allowed: [],
    file_types_denied: ["tiff", "jpg", "png"],
  });
  assert.equal(skipSettingsUpdate({ maxSizeMb: "0.5", allowed: "pdf", denied: "" }).max_attachment_size, 512 * 1024);
});

test("the skip settings form refuses a size that is not positive and types that are not extensions", () => {
  assert.throws(() => skipSettingsUpdate({ maxSizeMb: "0", allowed: "", denied: "" }), /size/);
  assert.throws(() => skipSettingsUpdate({ maxSizeMb: "abc", allowed: "", denied: "" }), /size/);
  assert.throws(() => skipSettingsUpdate({ maxSizeMb: "5", allowed: "*.pdf", denied: "" }), /\*\.pdf/);
});

test("opting one Account in to encrypted mail changes only that Account", () => {
  assert.deepEqual(encryptedMailUpdate("al@example.com/imap", true), {
    accounts: { "al@example.com/imap": { encrypted_mail: true } },
  });
});

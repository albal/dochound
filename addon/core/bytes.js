// Hashing and base64 for Attachment bytes. Works in Thunderbird's background
// page and in Node.

/** SHA-256 of `bytes` as lowercase hex. */
export async function sha256Hex(bytes) {
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
  return Array.from(digest, (b) => b.toString(16).padStart(2, "0")).join("");
}

/** Base64 of `bytes`. Uses `Uint8Array.prototype.toBase64` where it exists. */
export function toBase64(bytes) {
  return typeof bytes.toBase64 === "function" ? bytes.toBase64() : toBase64Fallback(bytes);
}

/** Base64 without `toBase64` (Thunderbird 128 lacks it). */
export function toBase64Fallback(bytes) {
  // String.fromCharCode(...bigArray) overflows the stack, so go in slices.
  const SLICE = 0x8000;
  let binary = "";
  for (let i = 0; i < bytes.length; i += SLICE) {
    binary += String.fromCharCode.apply(null, bytes.subarray(i, i + SLICE));
  }
  return btoa(binary);
}

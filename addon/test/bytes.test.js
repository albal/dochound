import { test } from "node:test";
import assert from "node:assert/strict";

import { toBase64Fallback } from "../core/bytes.js";

test("base64 without Uint8Array.toBase64 matches the standard encoding, even for large chunks", () => {
  assert.equal(toBase64Fallback(new Uint8Array(0)), "");
  assert.equal(toBase64Fallback(new TextEncoder().encode("abcd")), "YWJjZA==");
  const big = new Uint8Array(512 * 1024).map((_, i) => (i * 7) % 256);
  assert.equal(toBase64Fallback(big), Buffer.from(big).toString("base64"));
});

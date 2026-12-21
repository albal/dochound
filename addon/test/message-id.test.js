// Seam 2: Synthetic Message-IDs, worked out from Thunderbird MessageHeaders.

import { test } from "node:test";
import assert from "node:assert/strict";

import { messageIdOf } from "../core/message-id.js";

// A message with no Message-ID header, as Thunderbird presents it: it fills
// headerMessageId with "md5:" and a hash of the raw header block.
const NO_ID = {
  id: 42,
  headerMessageId: "md5:1B2M2Y8AsgTpgAmY7PhCfg==",
  date: new Date("2025-04-18T10:00:00Z"),
  author: "Scanner <scanner@office.example>",
  subject: "Scanned document",
  size: 48213,
  folder: { accountId: "account1", path: "/INBOX" },
};

test("a message with its own Message-ID keeps it, not marked synthetic", async () => {
  const id = await messageIdOf({ ...NO_ID, headerMessageId: "pcn-4711@council.example" });
  assert.deepEqual(id, { message_id: "pcn-4711@council.example", synthetic: false });
});

test("a message without a Message-ID gets a Synthetic Message-ID, marked synthetic", async () => {
  const id = await messageIdOf(NO_ID);
  assert.equal(id.synthetic, true);
  // SHA-256 of `[1744970400000,"Scanner <scanner@office.example>","Scanned document",48213]`,
  // worked out with `shasum -a 256`.
  assert.equal(
    id.message_id,
    "synthetic:" + "ab02b7c367ee7ee758adb00294004f7191706d33fb206223ea9175d986214464",
  );
});

test("an empty headerMessageId also gets a Synthetic Message-ID", async () => {
  const id = await messageIdOf({ ...NO_ID, headerMessageId: "" });
  assert.deepEqual(id, await messageIdOf(NO_ID));
});

test("the same message always gets the same Synthetic Message-ID", async () => {
  const first = await messageIdOf(NO_ID);
  // Thunderbird's own md5 changes when it rewrites status headers, the
  // message moves folder, or its id changes after a restart: none of that counts.
  const later = await messageIdOf({
    ...NO_ID,
    id: 977,
    headerMessageId: "md5:Xk2fJ0q8Vd1nYwq0Zs9pMw==",
    date: new Date(NO_ID.date.getTime()),
    folder: { accountId: "account1", path: "/[Gmail]/All Mail" },
  });
  assert.deepEqual(later, first);
});

test("messages that differ in Date, From, Subject or size get different Synthetic Message-IDs", async () => {
  const base = (await messageIdOf(NO_ID)).message_id;
  const variants = [
    { date: new Date("2025-04-18T10:00:01Z") },
    { author: "Scanner <scanner2@office.example>" },
    { subject: "Scanned document (2)" },
    { size: 48214 },
  ];
  const ids = await Promise.all(variants.map((v) => messageIdOf({ ...NO_ID, ...v })));
  for (const [i, id] of ids.entries()) assert.notEqual(id.message_id, base, JSON.stringify(variants[i]));
  assert.equal(new Set(ids.map((i) => i.message_id)).size, variants.length);
});

test("fields cannot run into each other to make the same Synthetic Message-ID", async () => {
  const a = await messageIdOf({ ...NO_ID, author: "a", subject: "bc" });
  const b = await messageIdOf({ ...NO_ID, author: "ab", subject: "c" });
  assert.notEqual(a.message_id, b.message_id);
});

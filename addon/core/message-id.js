// Message-IDs as DocHound stores them.
//
// Thunderbird never leaves `headerMessageId` empty: for a message with no
// Message-ID header it stores "md5:" plus an MD5 of the raw header block
// (nsParseMailbox.cpp). That block includes X-Mozilla-Status, -Status2 and
// -Keys, which Thunderbird rewrites as flags change and writes afresh when a
// message is copied, so the same message can get a different md5 in another
// folder or after a folder repair. DocHound therefore builds its own
// Synthetic Message-ID from Date, From, Subject and size, which do not change.

import { sha256Hex } from "./bytes.js";

/** Prefix of every Synthetic Message-ID. */
export const SYNTHETIC_PREFIX = "synthetic:";

/** True when Thunderbird found no Message-ID header in the message. */
export function hasOwnMessageId(header) {
  const id = header.headerMessageId ?? "";
  return id !== "" && !id.startsWith("md5:");
}

/**
 * The Synthetic Message-ID of a message (a Thunderbird MessageHeader):
 * "synthetic:" plus the SHA-256 of `[date ms, From, Subject, size]` as JSON.
 */
export async function syntheticMessageId(header) {
  const fields = [new Date(header.date).getTime(), header.author ?? "", header.subject ?? "", header.size ?? 0];
  return SYNTHETIC_PREFIX + (await sha256Hex(new TextEncoder().encode(JSON.stringify(fields))));
}

/**
 * The Message-ID DocHound records for a message: its own, or a Synthetic
 * Message-ID marked as synthetic when it has none.
 * @returns {Promise<{message_id: string, synthetic: boolean}>}
 */
export async function messageIdOf(header) {
  if (hasOwnMessageId(header)) return { message_id: header.headerMessageId, synthetic: false };
  return { message_id: await syntheticMessageId(header), synthetic: true };
}

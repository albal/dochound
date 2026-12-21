// Jobs as the add-on sees them: the status badge, live status polling, the
// OCR languages setting, and retrying or re-extracting a Blob.
//
// The daemon keeps no bytes once a Job has ended, so a retry or a forced
// re-extraction fetches the Attachment again through one of the Blob's
// Sightings and uploads it: a failed Blob's Job runs again, and with
// `forceOcr` the daemon re-extracts the Blob with forced OCR and replaces
// its text.
//
// Depends only on injected interfaces, like the indexing core:
// - `messages`: `getAttachmentFile(id, partName)`
// - `locate(sighting)`: the MessageHeader of a Sighting, or null; Open
//   Message's `locate` from ./open-message.js
// - `daemon`: `request(body)` from ./daemon-client.js

import { sha256Hex } from "./bytes.js";
import { uploadBlob } from "./indexer.js";
import { rebuildLabel } from "./visual.js";

/** Short form of a count for the badge, which fits about four characters. */
function short(n) {
  return n < 1000 ? String(n) : `${Math.floor(n / 1000)}k`;
}

const SKIP_LABELS = [
  ["encrypted", "encrypted"],
  ["too_large", "too large"],
  ["excluded_file_type", "excluded file type"],
];

/**
 * Status's Skipped Sighting counts as text, such as "2 encrypted, 1 too
 * large", leaving out reasons with none; empty when nothing was skipped.
 */
export function describeSkipped(skipped) {
  return SKIP_LABELS.filter(([key]) => skipped?.[key])
    .map(([key, label]) => `${skipped[key]} ${label}`)
    .join(", ");
}

/**
 * The toolbar badge for a Status reply: the number of Jobs still to do
 * (queued plus extracting), "!" when nothing is left to do but some Jobs
 * have failed that a retry could fix, and a pause sign while the queue is
 * paused. Jobs that failed permanently (the Attachment can never be read)
 * are counted in the title but don't raise "!". The title lists
 * every Job count and, on lines of their own, the Skipped Sightings by
 * reason and any embedding rebuild's progress; neither changes the badge
 * text, since they are not Jobs to do or failures.
 * @returns {{ text: string, title: string }}
 */
export function badgeFor({ jobs, paused, skipped, visual }) {
  const todo = jobs.queued + jobs.extracting;
  const unreadable = jobs.failed_permanently ?? 0;
  let text = todo ? short(todo) : jobs.failed - unreadable ? "!" : "";
  if (paused && todo) text = `‖${text}`;
  const title =
    `DocHound: ${jobs.queued} queued, ${jobs.extracting} extracting, ` +
    `${jobs.indexed} indexed, ${jobs.failed} failed` +
    (unreadable ? ` (${unreadable} can't be read)` : "") +
    (paused ? " (paused)" : "");
  const lines = [title];
  const skips = describeSkipped(skipped);
  if (skips) lines.push(`Skipped: ${skips}`);
  const rebuilding = rebuildLabel(visual);
  if (rebuilding) lines.push(`Visual Search: ${rebuilding}`);
  return { text, title: lines.join("\n") };
}

/**
 * Polls Status and hands each reply to `onStatus`. `kick()` polls at once
 * and then keeps polling every `interval` ms while Jobs are queued or
 * extracting (and the queue is not paused), so counts update live and
 * polling stops when there is nothing to watch. Call `kick()` after
 * anything that may queue Jobs.
 */
export function createStatusPoller({ daemon, onStatus, onError = () => {}, interval = 1500, setTimer = setTimeout }) {
  let polling = false;

  async function poll() {
    let status;
    try {
      status = await daemon.request({ op: "status" });
    } catch (e) {
      polling = false;
      onError(e);
      return;
    }
    onStatus(status);
    const busy = status.jobs.extracting > 0 || (status.jobs.queued > 0 && !status.paused);
    if (busy) setTimer(poll, interval);
    else polling = false;
  }

  return {
    async kick() {
      if (polling) return;
      polling = true;
      await poll();
    },
  };
}

/** The `ocr_languages` setting as the search tab shows it: "eng, deu". */
export function ocrLanguagesText(languages) {
  return languages.join(", ");
}

/**
 * The Settings update for the OCR languages field: tesseract language
 * codes, such as `eng` or `chi_sim`, separated by commas or spaces. Throws
 * an Error saying what is wrong.
 */
export function ocrLanguagesUpdate(text) {
  const languages = [];
  for (const code of String(text ?? "").split(/[\s,]+/).filter(Boolean)) {
    if (!/^[A-Za-z0-9_]{1,32}$/.test(code)) {
      throw new Error(`"${code}" is not a tesseract language code, such as eng or chi_sim`);
    }
    if (!languages.includes(code)) languages.push(code);
  }
  if (!languages.length) throw new Error("Give at least one OCR language, such as eng");
  return { ocr_languages: languages };
}

/**
 * Fetches a Blob's Attachment again through one of its Sightings, checking
 * it still has the Blob's bytes. Rejects if the message is gone or its
 * Attachment has changed.
 * @returns {Promise<{mime: string, bytes: Uint8Array}>}
 */
export async function fetchBlob({ messages, locate }, { hash, sighting }) {
  const header = await locate(sighting);
  if (!header) throw new Error(`cannot find the message ${sighting.message_id}; it may have been deleted`);
  const file = await messages.getAttachmentFile(header.id, sighting.part_name);
  const bytes = new Uint8Array(await file.arrayBuffer());
  if ((await sha256Hex(bytes)) !== hash) {
    throw new Error(`the Attachment in message ${sighting.message_id} has changed`);
  }
  return { mime: file.type, bytes };
}

/**
 * Retry and re-extract actions on a Blob, given as `{hash, sighting}`: a
 * Text Search result or a Status `recent_errors` entry.
 */
export function createJobActions({ messages, locate, daemon }) {
  return {
    /**
     * Fetches the Blob's Attachment again through its Sighting and uploads
     * it: a retry with `forceOcr: false`, a forced re-extraction with
     * `forceOcr: true`. Rejects if the message is gone, its Attachment no
     * longer has the Blob's bytes, or the daemon refuses (`busy` while the
     * Blob is extracting).
     * @returns {Promise<object>} the daemon's reply, normally `{job: "queued"}`
     */
    async resend({ hash, sighting }, { forceOcr }) {
      const { mime, bytes } = await fetchBlob({ messages, locate }, { hash, sighting });
      return uploadBlob(daemon, hash, mime, bytes, { forceOcr });
    },
  };
}

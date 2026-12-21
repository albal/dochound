// Jobs as the add-on sees them: the status badge, live status polling, and
// retrying or re-extracting a Blob.
//
// The daemon keeps no bytes once a Job has ended, so a retry or a forced
// re-extraction fetches the Attachment again through one of the Blob's
// Sightings and uploads it: a failed Blob's Job runs again, and with
// `forceOcr` the daemon re-extracts the Blob with forced OCR and replaces
// its text.
//
// Depends only on injected interfaces, like the indexing core:
// - `messages`: `query({headerMessageId})`, `continueList(listId)`,
//   `getAttachmentFile(id, partName)`
// - `accounts`: `get(accountId)`
// - `daemon`: `request(body)` from ./daemon-client.js

import { sha256Hex } from "./bytes.js";
import { accountKey, allMessages, uploadBlob } from "./indexer.js";

/** Short form of a count for the badge, which fits about four characters. */
function short(n) {
  return n < 1000 ? String(n) : `${Math.floor(n / 1000)}k`;
}

/**
 * The toolbar badge for a Status reply: the number of Jobs still to do
 * (queued plus extracting), "!" when nothing is left to do but some Jobs
 * have failed, and a pause sign while the queue is paused. The title lists
 * every count.
 * @returns {{ text: string, title: string }}
 */
export function badgeFor({ jobs, paused }) {
  const todo = jobs.queued + jobs.extracting;
  let text = todo ? short(todo) : jobs.failed ? "!" : "";
  if (paused && todo) text = `‖${text}`;
  const title =
    `DocHound: ${jobs.queued} queued, ${jobs.extracting} extracting, ` +
    `${jobs.indexed} indexed, ${jobs.failed} failed` +
    (paused ? " (paused)" : "");
  return { text, title };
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

/**
 * Retry and re-extract actions on a Blob, given as `{hash, sighting}`: a
 * Text Search result or a Status `recent_errors` entry.
 */
export function createJobActions({ messages, accounts, daemon }) {
  /** The Thunderbird message of a Sighting, in that Sighting's Account. */
  async function findMessage(sighting) {
    // TODO(#8): share the message lookup with Open Message, including the
    // header search for a Synthetic Message-ID.
    const list = await messages.query({ headerMessageId: sighting.message_id });
    const keys = new Map();
    let fallback = null;
    for await (const header of allMessages(messages, list)) {
      const accountId = header.folder.accountId;
      if (!keys.has(accountId)) {
        const account = await accounts.get(accountId);
        keys.set(accountId, account ? accountKey(account) : null);
      }
      if (keys.get(accountId) !== sighting.account.key) continue;
      if ((sighting.folders ?? []).includes(header.folder.path)) return header;
      fallback ??= header;
    }
    return fallback;
  }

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
      const header = await findMessage(sighting);
      if (!header) throw new Error(`cannot find the message ${sighting.message_id}; it may have been deleted`);
      const file = await messages.getAttachmentFile(header.id, sighting.part_name);
      const bytes = new Uint8Array(await file.arrayBuffer());
      if ((await sha256Hex(bytes)) !== hash) {
        throw new Error(`the Attachment in message ${sighting.message_id} has changed`);
      }
      return uploadBlob(daemon, hash, file.type, bytes, { forceOcr });
    },
  };
}

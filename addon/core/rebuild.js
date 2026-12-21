// Rebuilding image embeddings after a model change, driven by the add-on
// (ADR-0003). The daemon keeps no image bytes (ADR-0002), so it lists the
// image Blobs that need an embedding from the current model, and the
// add-on fetches each through its Sighting and uploads it embed-only: no
// text extraction and no OCR, queued behind ordinary Jobs. The same fills
// in images indexed while Visual Search was off or Immich was down.
//
// A run sends `batchSize` images, waits until the daemon has embedded them,
// then sends the next few, so few image bytes are staged at once. The
// daemon's list is the only state, so a run after a restart carries on
// with whatever is left. A run stops cleanly when Immich becomes
// unavailable or the queue is paused, and tries again after `retryAfter`;
// it stops without retrying when Visual Search is switched off, since
// switching it on runs it again.
//
// Depends only on injected interfaces:
// - `daemon`: `request(body)` from ./daemon-client.js
// - `messages`: `getAttachmentFile(id, partName)`
// - `locate(sighting)`: Open Message's `locate` from ./open-message.js

import { uploadBlob } from "./indexer.js";
import { fetchBlob } from "./jobs.js";

/**
 * Why a rebuild cannot go on now, from a Status reply: `null` when it can,
 * `"done"` when nothing is left, or the reason it must stop.
 */
function blocker(status) {
  const visual = status.visual;
  if (!visual || visual.state === "disabled") return "disabled";
  if (!visual.rebuild) return "done";
  if (visual.state !== "available") return "unavailable";
  if (status.paused) return "paused";
  return null;
}

/** True when the native host has gone, so carrying on is pointless. */
function lostHost(e) {
  return e?.code === "unavailable";
}

export function createEmbeddingRebuilder({
  daemon,
  messages,
  locate,
  batchSize = 3,
  pollInterval = 2000,
  retryAfter = 5 * 60_000,
  setTimer = setTimeout,
  sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
  onProgress = () => {},
}) {
  let running = false;
  let retryScheduled = false;

  async function status() {
    const s = await daemon.request({ op: "status" });
    onProgress(s);
    return s;
  }

  /** Waits until the embed-only uploads sent so far have been embedded. */
  async function waitForBatch() {
    for (;;) {
      const s = await status();
      if (blocker(s) || !s.visual.rebuild.queued) return s;
      await sleep(pollInterval);
    }
  }

  /** One pass over the daemon's list. */
  async function pass() {
    const result = { embedded: 0, skipped: [], stopped: null };
    let stop = blocker(await status());
    let after = null;
    while (!stop) {
      const page = await daemon.request({ op: "embeddings_to_rebuild", after, limit: batchSize });
      for (const blob of page.blobs) {
        try {
          const { mime, bytes } = await fetchBlob({ messages, locate }, blob);
          const reply = await uploadBlob(daemon, blob.hash, mime, bytes, { embedOnly: true });
          if (reply.queued) result.embedded++;
        } catch (e) {
          if (lostHost(e)) throw e;
          if (e?.code === "visual_unavailable") {
            stop = "disabled";
            break;
          }
          result.skipped.push({ hash: blob.hash, filename: blob.sighting.filename, error: e.message });
        }
      }
      if (stop) break;
      stop = blocker(await waitForBatch());
      if (!page.next_after) break;
      after = page.next_after;
    }
    if (stop && stop !== "done") result.stopped = stop;
    return result;
  }

  async function run() {
    if (running) return null;
    running = true;
    try {
      const result = await pass();
      if ((result.stopped === "unavailable" || result.stopped === "paused") && !retryScheduled) {
        retryScheduled = true;
        setTimer(() => {
          retryScheduled = false;
          return run();
        }, retryAfter);
      }
      return result;
    } finally {
      running = false;
    }
  }

  return {
    /**
     * Rebuilds what the daemon lists, unless a run is already going.
     * @returns {Promise<{embedded: number, skipped: object[], stopped: string|null}|null>}
     *   `null` when a run was already going; `stopped` is `"unavailable"`,
     *   `"paused"` or `"disabled"` when the run stopped early.
     */
    run,
  };
}

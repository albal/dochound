// Indexing runs as the add-on shows them: how far the current run has got
// (messages walked out of the folder's total, attachments found and sent),
// how many runs wait behind it, and how the last run ended.
//
// A folder walk sends the daemon nothing for messages without attachments,
// so the daemon's Job counts alone can sit still for a long time while a
// big folder is walked. This is what shows that it is moving.

/** A count with thousands separators, such as "12,345". */
function count(n) {
  return n.toLocaleString("en-US");
}

/** "1 message", "2 messages". */
function plural(n, word) {
  return `${count(n)} ${word}${n === 1 ? "" : "s"}`;
}

/**
 * How far a run has got, such as "1,234 of 45,678 messages · 56 attachments
 * · 12 sent · 3 could not be read". The total is left out when unknown.
 */
function describeCounts({ messages, total, sightings, uploaded, failed }) {
  const parts = [total == null ? plural(messages, "message") : `${count(messages)} of ${plural(total, "message")}`];
  parts.push(plural(sightings, "attachment"));
  if (uploaded) parts.push(`${count(uploaded)} sent`);
  if (failed) parts.push(`${count(failed)} could not be read`);
  return parts.join(" · ");
}

/**
 * The line for a run: the current one, such as "Indexing All Mail: 1,234 of
 * 45,678 messages · 56 attachments (1 more run waiting)", or the last one
 * once it has ended, such as "Indexed All Mail: …" or "Indexing All Mail
 * stopped: <error> (after …)". Empty when there has been no run.
 * @param {{current: object|null, last: object|null, waiting: number}} state
 */
export function progressLabel({ current, last, waiting = 0 }) {
  const more = waiting ? ` (${plural(waiting, "more run")} waiting)` : "";
  if (current) return `Indexing ${current.what}: ${describeCounts(current)}${more}`;
  if (!last) return "";
  if (last.error) return `Indexing ${last.what} stopped: ${last.error} (after ${describeCounts(last)})`;
  return `Indexed ${last.what}: ${describeCounts(last)}`;
}

/**
 * The toolbar badge while a run is going: the share of the folder walked,
 * such as "37%", or the messages walked so far when the total is unknown,
 * such as "1.2k". Fits about four characters.
 */
export function progressBadge({ messages, total }) {
  if (total) return `${Math.min(99, Math.floor((messages / total) * 100))}%`;
  if (messages < 1000) return String(messages);
  return messages < 10000 ? `${(Math.floor(messages / 100) / 10).toFixed(1)}k` : `${Math.floor(messages / 1000)}k`;
}

/**
 * Tracks indexing runs and calls `onChange(state)` when there is something
 * new to show: at once when a run is queued, starts or ends, and at most
 * every `interval` ms while it walks messages, so a big folder doesn't flood
 * the badge and the search tab. `state` is `{current, last, waiting}`;
 * `current` and `last` are `{what, messages, total, sightings, uploaded,
 * failed, error?}` with `failed` a count.
 */
export function createProgressTracker({ onChange = () => {}, interval = 500, now = Date.now } = {}) {
  let current = null;
  let last = null;
  let waiting = 0;
  let shownAt = -Infinity;

  const state = () => ({ current: current && { ...current }, last: last && { ...last }, waiting });
  const show = () => {
    shownAt = now();
    onChange(state());
  };

  return {
    state,

    /** A run was asked for; it waits until the one before it ends. */
    queued() {
      waiting++;
      show();
    },

    /** The next run starts. `total` is the folder's message count, or null. */
    start(what, total = null) {
      waiting = Math.max(0, waiting - 1);
      current = { what, messages: 0, total, sightings: 0, uploaded: 0, failed: 0 };
      show();
    },

    /** The running totals from the indexer's `onProgress`. */
    update({ messages, sightings, uploaded, failed }) {
      if (!current) return;
      Object.assign(current, { messages, sightings, uploaded, failed: failed.length });
      if (now() - shownAt >= interval) show();
    },

    /** The run ended: with its final totals, or with the error that stopped it. */
    finish({ totals, error } = {}) {
      if (!current) return;
      if (totals) this.update(totals);
      last = { ...current, ...(error ? { error } : {}) };
      current = null;
      show();
    },
  };
}

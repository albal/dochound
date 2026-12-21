// Indexing progress: the badge and line that show how far a folder walk has
// got, and how the last run ended.

import { test } from "node:test";
import assert from "node:assert/strict";

import { createProgressTracker, progressBadge, progressLabel } from "../core/progress.js";

const run = (overrides = {}) => ({ what: "All Mail", messages: 0, total: null, sightings: 0, uploaded: 0, failed: 0, ...overrides });

test("the line shows messages walked out of the folder's total, and what was found", () => {
  const current = run({ messages: 1234, total: 45678, sightings: 56, uploaded: 12, failed: 3 });
  assert.equal(
    progressLabel({ current, last: null, waiting: 0 }),
    "Indexing All Mail: 1,234 of 45,678 messages · 56 attachments · 12 sent · 3 could not be read",
  );
});

test("the line leaves out an unknown total, and counts nothing sent or failed as nothing", () => {
  const current = run({ what: "selected messages", messages: 1, sightings: 1 });
  assert.equal(progressLabel({ current, last: null, waiting: 0 }), "Indexing selected messages: 1 message · 1 attachment");
});

test("the line says how many runs wait behind the current one", () => {
  assert.match(progressLabel({ current: run(), last: null, waiting: 2 }), / \(2 more runs waiting\)$/);
});

test("after a run, the line says how it ended, with the error that stopped it", () => {
  const done = run({ messages: 10, total: 10, sightings: 4, uploaded: 4 });
  assert.equal(progressLabel({ current: null, last: done }), "Indexed All Mail: 10 of 10 messages · 4 attachments · 4 sent");
  const stopped = run({ messages: 7, total: 10, error: "No such native application dochound" });
  assert.equal(
    progressLabel({ current: null, last: stopped }),
    "Indexing All Mail stopped: No such native application dochound (after 7 of 10 messages · 0 attachments)",
  );
  assert.equal(progressLabel({ current: null, last: null }), "");
});

test("the badge shows the share walked, never 100% before the end, or a short count without a total", () => {
  assert.equal(progressBadge({ messages: 0, total: 45678 }), "0%");
  assert.equal(progressBadge({ messages: 17000, total: 45678 }), "37%");
  assert.equal(progressBadge({ messages: 45678, total: 45678 }), "99%");
  assert.equal(progressBadge({ messages: 999, total: null }), "999");
  assert.equal(progressBadge({ messages: 1234, total: null }), "1.2k");
  assert.equal(progressBadge({ messages: 45678, total: 0 }), "45k");
});

test("the tracker shows a run at once when it is queued, starts and ends, and updates at most every interval", () => {
  let clock = 0;
  const shown = [];
  const tracker = createProgressTracker({ onChange: (s) => shown.push(s), interval: 500, now: () => clock });
  const totals = (messages) => ({ messages, sightings: messages, uploaded: 0, failed: [] });

  tracker.queued();
  assert.equal(shown.at(-1).waiting, 1);
  tracker.start("All Mail", 3);
  assert.deepEqual(shown.at(-1), { current: run({ total: 3 }), last: null, waiting: 0 });

  clock = 100;
  tracker.update(totals(1));
  assert.equal(shown.length, 2, "too soon after the start to show again");
  clock = 600;
  tracker.update(totals(2));
  assert.equal(shown.at(-1).current.messages, 2);

  clock = 700;
  tracker.finish({ totals: { ...totals(3), failed: [{ filename: "a.pdf", error: "unreadable" }] } });
  assert.deepEqual(shown.at(-1), {
    current: null,
    last: run({ messages: 3, total: 3, sightings: 3, failed: 1 }),
    waiting: 0,
  });
});

test("a run that stops keeps the counts it reached and the error", () => {
  const tracker = createProgressTracker({ interval: 0 });
  tracker.start("All Mail", 100);
  tracker.update({ messages: 40, sightings: 5, uploaded: 2, failed: [] });

  tracker.finish({ error: "the daemon went away" });

  assert.deepEqual(tracker.state(), {
    current: null,
    last: run({ messages: 40, total: 100, sightings: 5, uploaded: 2, error: "the daemon went away" }),
    waiting: 0,
  });
});

test("the state handed out is a copy, so later updates don't change what was shown", () => {
  const tracker = createProgressTracker({ interval: 0 });
  tracker.start("Inbox");
  const before = tracker.state();
  tracker.update({ messages: 5, sightings: 0, uploaded: 0, failed: [] });
  assert.equal(before.current.messages, 0);
});

// Seam 2, Jobs: the status badge, live status polling, and retrying or
// re-extracting a Blob by fetching its Attachment again through a Sighting.

import { test } from "node:test";
import assert from "node:assert/strict";

import {
  badgeFor,
  createJobActions,
  createStatusPoller,
  describeSkipped,
  ocrLanguagesText,
  ocrLanguagesUpdate,
} from "../core/jobs.js";
import { connectDaemon } from "../core/daemon-client.js";
import { sha256Hex } from "../core/bytes.js";
import { createMessageOpener } from "../core/open-message.js";
import { fakeMailProfile, fakeNativePort } from "./fakes.js";

const status = (jobs, { paused = false, recent_errors = [], skipped = {} } = {}) => ({
  result: "status",
  jobs: { queued: 0, extracting: 0, indexed: 0, failed: 0, ...jobs },
  paused,
  recent_errors,
  skipped: { encrypted: 0, too_large: 0, excluded_file_type: 0, ...skipped },
});

// The badge.

test("the badge counts Jobs still to do and the title lists every state", () => {
  const badge = badgeFor(status({ queued: 12, extracting: 2, indexed: 340, failed: 3 }));
  assert.equal(badge.text, "14");
  assert.equal(badge.title, "DocHound: 12 queued, 2 extracting, 340 indexed, 3 failed");
});

test("with nothing to do the badge is empty, or warns when Jobs have failed", () => {
  assert.equal(badgeFor(status({ indexed: 5 })).text, "");
  const failed = badgeFor(status({ indexed: 5, failed: 1 }));
  assert.equal(failed.text, "!");
  assert.match(failed.title, /1 failed/);
});

test("Jobs that failed permanently are counted in the title but don't raise the badge's '!'", () => {
  const unreadable = badgeFor(status({ indexed: 5, failed: 2, failed_permanently: 2 }));
  assert.equal(unreadable.text, "", "nothing a retry could fix");
  assert.equal(unreadable.title, "DocHound: 0 queued, 0 extracting, 5 indexed, 2 failed (2 can't be read)");
  assert.equal(badgeFor(status({ indexed: 5, failed: 3, failed_permanently: 2 })).text, "!", "one could be retried");
  assert.equal(badgeFor(status({ indexed: 5, failed: 1 })).text, "!", "an older daemon reports no permanent count");
});

test("a paused queue shows a pause sign and says so in the title", () => {
  const badge = badgeFor(status({ queued: 4 }, { paused: true }));
  assert.equal(badge.text, "‖4");
  assert.match(badge.title, /4 queued.*\(paused\)$/);
});

test("Skipped Sightings are counted by reason in the title, separate from the Job states", () => {
  const badge = badgeFor(status({ indexed: 5 }, { skipped: { encrypted: 2, too_large: 1, excluded_file_type: 4 } }));
  assert.equal(badge.text, "", "skips are not work to do or failures");
  assert.equal(
    badge.title,
    "DocHound: 0 queued, 0 extracting, 5 indexed, 0 failed\nSkipped: 2 encrypted, 1 too large, 4 excluded file type",
  );
});

test("the title leaves out Skipped Sightings when there are none, or the daemon is too old to count them", () => {
  assert.doesNotMatch(badgeFor(status({ indexed: 5 })).title, /Skipped/);
  const { skipped, ...old } = status({ indexed: 5 });
  assert.doesNotMatch(badgeFor(old).title, /Skipped/);
});

test("skip counts are described with only the reasons that occur", () => {
  assert.equal(describeSkipped({ encrypted: 0, too_large: 3, excluded_file_type: 1 }), "3 too large, 1 excluded file type");
  assert.equal(describeSkipped({ encrypted: 0, too_large: 0, excluded_file_type: 0 }), "");
  assert.equal(describeSkipped(undefined), "");
});

test("the title shows an embedding rebuild's progress on a line of its own", () => {
  const visual = { state: "available", model: "m", embedded: 3, images: 14, rebuild: { done: 3, total: 14, queued: 1 } };
  const badge = badgeFor({ ...status({ indexed: 14 }), visual });
  assert.equal(badge.text, "", "a rebuild is not Jobs to do");
  assert.equal(badge.title, "DocHound: 0 queued, 0 extracting, 14 indexed, 0 failed\nVisual Search: rebuilding 3/14");
  assert.doesNotMatch(badgeFor({ ...status({ indexed: 14 }), visual: { ...visual, rebuild: undefined } }).title, /rebuilding/);
});

test("very large counts are shortened to fit the badge", () => {
  assert.equal(badgeFor(status({ queued: 12_345 })).text, "12k");
});

// Live status.

/** Timers the test fires by hand. */
function manualTimers() {
  const pending = [];
  return {
    pending,
    setTimer: (fn, ms) => pending.push({ fn, ms }),
    async fire() {
      const { fn } = pending.shift();
      await fn();
    },
  };
}

function scriptedDaemon(replies) {
  const sent = [];
  return {
    sent,
    async request(body) {
      sent.push(body);
      return replies.shift();
    },
  };
}

test("the status poller keeps polling while Jobs are queued or extracting, then stops", async () => {
  const daemon = scriptedDaemon([status({ queued: 2 }), status({ extracting: 1, indexed: 1 }), status({ indexed: 2 })]);
  const timers = manualTimers();
  const seen = [];
  const poller = createStatusPoller({ daemon, onStatus: (s) => seen.push(s.jobs), setTimer: timers.setTimer, interval: 1500 });

  await poller.kick();
  assert.equal(timers.pending.length, 1);
  assert.equal(timers.pending[0].ms, 1500);
  await timers.fire();
  await timers.fire();

  assert.deepEqual(daemon.sent, [{ op: "status" }, { op: "status" }, { op: "status" }]);
  assert.deepEqual(seen.map((j) => j.indexed), [0, 1, 2]);
  assert.equal(timers.pending.length, 0, "an idle queue is not polled");
});

test("kicking the poller while it is already polling does not start a second loop", async () => {
  const daemon = scriptedDaemon([status({ queued: 1 }), status({ queued: 1 }), status({})]);
  const timers = manualTimers();
  const poller = createStatusPoller({ daemon, onStatus: () => {}, setTimer: timers.setTimer });

  await poller.kick();
  await poller.kick();
  assert.equal(daemon.sent.length, 1);
  assert.equal(timers.pending.length, 1);
});

test("a paused queue is not polled, since nothing changes until it resumes", async () => {
  const daemon = scriptedDaemon([status({ queued: 3 }, { paused: true })]);
  const timers = manualTimers();
  const poller = createStatusPoller({ daemon, onStatus: () => {}, setTimer: timers.setTimer });
  await poller.kick();
  assert.equal(timers.pending.length, 0);
});

test("a failed status request is reported and polling stops", async () => {
  const daemon = { request: async () => { throw new Error("the native host is not connected"); } };
  const timers = manualTimers();
  const errors = [];
  const poller = createStatusPoller({ daemon, onStatus: () => {}, onError: (e) => errors.push(e.message), setTimer: timers.setTimer });
  await poller.kick();
  assert.deepEqual(errors, ["the native host is not connected"]);
  assert.equal(timers.pending.length, 0);
});

// Retry and re-extract.

const HOME = { id: "account1", name: "Home", type: "imap", identities: [{ email: "al@example.com" }] };
const WORK = { id: "account2", name: "Work", type: "imap", identities: [{ email: "al@work.example" }] };
const INVOICE = new TextEncoder().encode("the scanned invoice");

const message = (bytes, extra = {}) => ({
  headerMessageId: "inv@example.com",
  author: "Supplier <billing@supplier.example>",
  subject: "Invoice",
  date: new Date("2025-05-01T09:00:00Z"),
  size: 1234,
  attachments: [{ partName: "1.2", name: "invoice.pdf", contentType: "application/pdf", bytes }],
  ...extra,
});

/**
 * Job actions over a fake profile: the Home Account's Inbox holds the
 * invoice, and the Work Account holds a different message with the same
 * Message-ID. The message is found the way Open Message finds it.
 */
async function actionsSetup({ port = fakeNativePort(), bytes = INVOICE } = {}) {
  const profile = fakeMailProfile([
    { ...HOME, folders: [{ path: "/INBOX", messages: [message(bytes)] }] },
    { ...WORK, folders: [{ path: "/INBOX", messages: [message(new TextEncoder().encode("other"))] }] },
  ]);
  const daemon = connectDaemon(port);
  const opener = createMessageOpener({ ...profile, daemon });
  const actions = createJobActions({ messages: profile.messages, locate: opener.locate, daemon });
  const target = {
    hash: await sha256Hex(bytes),
    sighting: {
      account: { key: "al@example.com/imap", id_hint: "account1" },
      message_id: "inv@example.com",
      synthetic: false,
      part_name: "1.2",
      folders: ["/INBOX"],
    },
  };
  return { actions, port, target };
}

test("re-extracting fetches the Attachment again through its Sighting and uploads it with forced OCR", async () => {
  const { actions, port, target } = await actionsSetup();

  const reply = await actions.resend(target, { forceOcr: true });

  assert.equal(reply.job, "queued");
  const uploads = port.sent.filter((m) => m.op === "upload_blob");
  assert.equal(uploads.length, 1);
  assert.equal(uploads[0].hash, target.hash);
  assert.equal(uploads[0].mime, "application/pdf");
  assert.equal(uploads[0].force_ocr, true);
  assert.deepEqual(port.uploads.get(target.hash), INVOICE);
  assert.deepEqual(port.sent.map((m) => m.op), ["upload_blob"], "no Sighting is recorded again");
});

test("retrying a failed Job uploads the bytes again without forced OCR or asking Check Blob", async () => {
  const port = fakeNativePort({
    check_blob: () => ({ result: "blob_checked", known: true, job: "failed", error: "damaged PDF" }),
  });
  const { actions, target } = await actionsSetup({ port });
  await actions.resend(target, { forceOcr: false });
  assert.deepEqual(port.sent.map((m) => m.op), ["upload_blob"]);
  assert.equal(port.sent[0].force_ocr, false);
});

test("the message is looked for in the Sighting's Account, and other bytes are never sent", async () => {
  const { actions, port, target } = await actionsSetup();
  const work = { ...target, sighting: { ...target.sighting, account: { key: "al@work.example/imap", id_hint: "account2" } } };

  await assert.rejects(actions.resend(work, { forceOcr: true }), /has changed/);
  assert.equal(port.sent.filter((m) => m.op === "upload_blob").length, 0);
});

test("a message that can no longer be found is reported", async () => {
  const { actions, target } = await actionsSetup();
  const gone = { ...target, sighting: { ...target.sighting, message_id: "deleted@example.com" } };
  await assert.rejects(actions.resend(gone, { forceOcr: true }), /cannot find the message/i);
});

test("a large Attachment is re-sent in chunks, with forced OCR on every chunk", async () => {
  const bytes = new Uint8Array(600 * 1024).map((_, i) => i % 251);
  const { actions, port, target } = await actionsSetup({ bytes });
  await actions.resend(target, { forceOcr: true });
  const uploads = port.sent.filter((m) => m.op === "upload_blob");
  assert.deepEqual(uploads.map((m) => [m.done, m.force_ocr]), [[false, true], [true, true]]);
  assert.deepEqual(port.uploads.get(target.hash), bytes);
});

test("a daemon refusal, such as a Blob still extracting, is passed on", async () => {
  const port = fakeNativePort({
    upload_blob: () => ({ result: "error", code: "busy", message: "the Blob is being extracted" }),
  });
  const { actions, target } = await actionsSetup({ port });
  await assert.rejects(actions.resend(target, { forceOcr: true }), (e) => e.code === "busy");
});

// The OCR languages field in the search tab's settings.

test("the OCR languages field shows the codes as a comma-separated list", () => {
  assert.equal(ocrLanguagesText(["eng", "deu", "chi_sim"]), "eng, deu, chi_sim");
});

test("the OCR languages field becomes a Settings update, accepting commas or spaces", () => {
  assert.deepEqual(ocrLanguagesUpdate(" eng,deu  chi_sim, eng "), { ocr_languages: ["eng", "deu", "chi_sim"] });
});

test("the OCR languages field refuses an empty list and codes tesseract would not know", () => {
  assert.throws(() => ocrLanguagesUpdate(" , "), /at least one/i);
  assert.throws(() => ocrLanguagesUpdate("eng, de-DE"), /"de-DE"/);
});

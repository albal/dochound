// Seam 2, Jobs: the status badge, live status polling, and retrying or
// re-extracting a Blob by fetching its Attachment again through a Sighting.

import { test } from "node:test";
import assert from "node:assert/strict";

import { badgeFor, createJobActions, createStatusPoller } from "../core/jobs.js";
import { connectDaemon } from "../core/daemon-client.js";
import { sha256Hex } from "../core/bytes.js";
import { fakeAccountsApi, fakeMessagesApi, fakeNativePort } from "./fakes.js";

const status = (jobs, { paused = false, recent_errors = [] } = {}) => ({
  result: "status",
  jobs: { queued: 0, extracting: 0, indexed: 0, failed: 0, ...jobs },
  paused,
  recent_errors,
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

test("a paused queue shows a pause sign and says so in the title", () => {
  const badge = badgeFor(status({ queued: 4 }, { paused: true }));
  assert.equal(badge.text, "‖4");
  assert.match(badge.title, /4 queued.*\(paused\)$/);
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

const ACCOUNT = { id: "account1", name: "Home", type: "imap", identities: [{ email: "al@example.com" }] };
const OTHER_ACCOUNT = { id: "account2", name: "Work", type: "imap", identities: [{ email: "al@work.example" }] };
const INBOX = { id: "account1://INBOX", accountId: "account1", path: "/INBOX", name: "Inbox" };
const WORK_INBOX = { id: "account2://INBOX", accountId: "account2", path: "/INBOX", name: "Inbox" };

const BYTES = new TextEncoder().encode("the scanned invoice");

async function actionsSetup({ port = fakeNativePort(), bytes = BYTES } = {}) {
  const pdf = { partName: "1.2", name: "invoice.pdf", contentType: "application/pdf", bytes };
  const other = { partName: "1.2", name: "other.pdf", contentType: "application/pdf", bytes: new TextEncoder().encode("other") };
  const messages = fakeMessagesApi(
    { 7: { attachments: [pdf] }, 8: { attachments: [other] } },
    {
      folders: {
        [INBOX.id]: [{ id: 7, headerMessageId: "inv@example.com", folder: INBOX }],
        [WORK_INBOX.id]: [{ id: 8, headerMessageId: "inv@example.com", folder: WORK_INBOX }],
      },
    },
  );
  const actions = createJobActions({
    messages,
    accounts: fakeAccountsApi([ACCOUNT, OTHER_ACCOUNT]),
    daemon: connectDaemon(port),
  });
  const target = {
    hash: await sha256Hex(BYTES),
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
  assert.deepEqual(port.uploads.get(target.hash), BYTES);
  assert.deepEqual(port.sent.map((m) => m.op), ["upload_blob"], "no Sighting is recorded again");
});

test("retrying a failed Job uploads the bytes again without forced OCR", async () => {
  const { actions, port, target } = await actionsSetup();
  await actions.resend(target, { forceOcr: false });
  const [upload] = port.sent.filter((m) => m.op === "upload_blob");
  assert.equal(upload.force_ocr, false);
});

test("only the message in the Sighting's Account is used, though another Account has the same Message-ID", async () => {
  const { actions, port, target } = await actionsSetup();
  const work = { ...target, sighting: { ...target.sighting, account: { key: "al@work.example/imap", id_hint: "account2" } } };

  await assert.rejects(actions.resend(work, { forceOcr: true }), /has changed/);
  assert.equal(port.sent.length, 0, "bytes that don't match the Blob are never sent");
});

test("a message that can no longer be found is reported", async () => {
  const { actions, target } = await actionsSetup();
  const gone = { ...target, sighting: { ...target.sighting, message_id: "deleted@example.com" } };
  await assert.rejects(actions.resend(gone, { forceOcr: true }), /cannot find the message/i);
});

test("a large Attachment is re-sent in chunks, with forced OCR on every chunk", async () => {
  const bytes = new Uint8Array(600 * 1024).map((_, i) => i % 251);
  const { actions, port } = await actionsSetup({ bytes });
  const target = {
    hash: await sha256Hex(bytes),
    sighting: { account: { key: "al@example.com/imap" }, message_id: "inv@example.com", part_name: "1.2", folders: ["/INBOX"] },
  };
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

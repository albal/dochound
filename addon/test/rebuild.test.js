// Seam 2, rebuilding image embeddings: the add-on lists the image Blobs
// the daemon needs an embedding for, fetches each through its Sighting and
// uploads it embed-only, a few at a time (ADR-0003).

import { test } from "node:test";
import assert from "node:assert/strict";

import { createEmbeddingRebuilder } from "../core/rebuild.js";
import { sha256Hex } from "../core/bytes.js";
import { DaemonError } from "../core/daemon-client.js";
import { createMessageOpener } from "../core/open-message.js";
import { fakeMailProfile } from "./fakes.js";

const HOME = { id: "account1", name: "Home", type: "imap", identities: [{ email: "al@example.com" }] };
const enc = (s) => new TextEncoder().encode(s);

/**
 * A fake daemon holding image Blobs that need an embedding from the
 * current model. Embed-only uploads queue work, which "runs" when Status
 * is next asked for: it embeds the image if Immich is up, and otherwise
 * leaves it to do and reports Visual Search unavailable.
 */
function fakeDaemon(images, { immichUp = true, paused = false } = {}) {
  const state = {
    immichUp,
    paused,
    enabled: true,
    /** hash -> { needs, sighting } */
    images: new Map(),
    queue: [],
    sent: [],
    pending: new Map(),
    /** Most embed-only uploads waiting at once. */
    maxQueued: 0,
  };
  for (const img of images) state.images.set(img.hash, { needs: img.needs ?? true, sighting: img.sighting });

  function run() {
    if (state.paused) return;
    for (const hash of state.queue.splice(0)) {
      if (state.immichUp) state.images.get(hash).needs = false;
    }
  }

  function status() {
    run();
    const all = [...state.images.values()];
    const left = all.filter((i) => i.needs).length;
    const visual = {
      state: !state.enabled ? "disabled" : state.immichUp ? "available" : "unavailable",
      model: "ViT-B-32__openai",
      embedded: all.length - left,
      images: all.length,
    };
    if (state.enabled && left) visual.rebuild = { done: all.length - left, total: all.length, queued: state.queue.length };
    return { result: "status", jobs: { queued: 0, extracting: 0, indexed: all.length, failed: 0 }, paused: state.paused, visual };
  }

  return {
    state,
    left: () => [...state.images.entries()].filter(([, i]) => i.needs).map(([h]) => h),
    async request(body) {
      state.sent.push(body);
      switch (body.op) {
        case "status":
          return status();
        case "embeddings_to_rebuild": {
          const todo = [...state.images.entries()]
            .filter(([h, i]) => i.needs && !state.queue.includes(h) && h > (body.after ?? ""))
            .sort(([a], [b]) => (a < b ? -1 : 1));
          const page = todo.slice(0, body.limit);
          return {
            result: "embeddings_to_rebuild",
            blobs: page.map(([hash, i]) => ({ hash, sighting: i.sighting })),
            next_after: todo.length > body.limit ? page.at(-1)[0] : null,
          };
        }
        case "upload_blob": {
          const parts = state.pending.get(body.hash) ?? [];
          parts.push(body.data);
          if (!body.done) {
            state.pending.set(body.hash, parts);
            return { result: "chunk_stored" };
          }
          state.pending.delete(body.hash);
          assert.equal(body.embed_only, true, "a rebuild upload is embed-only");
          if (!state.enabled) {
            const e = new Error("Visual Search is switched off");
            e.code = "visual_unavailable";
            throw e;
          }
          state.queue.push(body.hash);
          state.maxQueued = Math.max(state.maxQueued, state.queue.length);
          return { result: "embedding_queued", queued: true };
        }
        default:
          throw new Error(`unexpected request ${body.op}`);
      }
    },
  };
}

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

/**
 * A profile whose Inbox holds one message per label, each with the image
 * `<label>.png`, and a fake daemon that needs all of them rebuilt.
 */
async function setup(labels, { daemonOptions, gone = [] } = {}) {
  const messages = [];
  const images = [];
  for (const label of labels) {
    const bytes = enc(`\x89PNG ${label}`);
    const hash = await sha256Hex(bytes);
    const message_id = `${label}@example.com`;
    if (!gone.includes(label)) {
      messages.push({
        headerMessageId: message_id,
        author: "Al <al@example.com>",
        subject: label,
        date: new Date("2025-05-01T09:00:00Z"),
        size: 100,
        attachments: [{ partName: "1.2", name: `${label}.png`, contentType: "image/png", bytes }],
      });
    }
    images.push({
      hash,
      sighting: {
        account: { key: "al@example.com/imap", id_hint: "account1" },
        message_id,
        synthetic: false,
        part_name: "1.2",
        filename: `${label}.png`,
        folders: ["/INBOX"],
      },
    });
  }
  const profile = fakeMailProfile([{ ...HOME, folders: [{ path: "/INBOX", messages }] }]);
  const daemon = fakeDaemon(images, daemonOptions);
  const opener = createMessageOpener({ ...profile, daemon });
  const timers = manualTimers();
  const make = (options = {}) =>
    createEmbeddingRebuilder({
      daemon,
      messages: profile.messages,
      locate: opener.locate,
      setTimer: timers.setTimer,
      sleep: async () => {},
      ...options,
    });
  const hashOf = Object.fromEntries(images.map((i) => [i.sighting.filename, i.hash]));
  return { daemon, make, timers, hashOf };
}

const uploads = (daemon) => daemon.state.sent.filter((m) => m.op === "upload_blob");

test("every image the daemon lists is fetched through its Sighting and uploaded embed-only", async () => {
  const { daemon, make, hashOf } = await setup(["cat", "dog", "kitten"]);

  const result = await make().run();

  assert.deepEqual(daemon.left(), []);
  assert.deepEqual(uploads(daemon).map((u) => u.hash).sort(), [hashOf["cat.png"], hashOf["dog.png"], hashOf["kitten.png"]].sort());
  for (const u of uploads(daemon)) {
    assert.equal(u.embed_only, true);
    assert.equal(u.force_ocr, undefined, "no OCR is asked for");
    assert.equal(u.mime, "image/png");
  }
  assert.ok(!daemon.state.sent.some((m) => m.op === "record_sighting"), "no Sighting is recorded again");
  assert.deepEqual(result, { embedded: 3, skipped: [], stopped: null });
});

test("images are sent a few at a time, each batch once the last is embedded", async () => {
  const { daemon, make } = await setup(["a", "b", "c", "d", "e", "f", "g"]);
  await make({ batchSize: 3 }).run();
  assert.deepEqual(daemon.left(), []);
  assert.equal(daemon.state.maxQueued, 3);
});

test("nothing is sent when there is nothing to rebuild", async () => {
  const { daemon, make } = await setup(["cat"]);
  daemon.state.images.forEach((i) => (i.needs = false));
  const result = await make().run();
  assert.deepEqual(daemon.state.sent.map((m) => m.op), ["status"]);
  assert.deepEqual(result, { embedded: 0, skipped: [], stopped: null });
});

test("nothing is sent while Visual Search is off", async () => {
  const { daemon, make, timers } = await setup(["cat"]);
  daemon.state.enabled = false;
  const result = await make().run();
  assert.deepEqual(daemon.state.sent.map((m) => m.op), ["status"]);
  assert.equal(result.stopped, "disabled");
  // Switching it on runs the rebuild again, so nothing is scheduled.
  assert.equal(timers.pending.length, 0);
});

test("with Immich down nothing is sent, and the rebuild tries again later", async () => {
  const { daemon, make, timers } = await setup(["cat"], { daemonOptions: { immichUp: false } });
  const result = await make({ retryAfter: 60_000 }).run();
  assert.equal(uploads(daemon).length, 0);
  assert.equal(result.stopped, "unavailable");
  assert.equal(timers.pending.length, 1);
  assert.equal(timers.pending[0].ms, 60_000);

  daemon.state.immichUp = true;
  await timers.fire();
  assert.deepEqual(daemon.left(), []);
});

test("Immich going down stops the rebuild after the batch in hand, and it resumes once Immich is back", async () => {
  const { daemon, make, timers } = await setup(["a", "b", "c", "d", "e", "f"]);
  const rebuilder = make({ batchSize: 2 });
  // Immich goes down once the first batch has been sent, before it is embedded.
  const request = daemon.request;
  let wentDown = false;
  daemon.request = async (body) => {
    if (body.op === "status" && uploads(daemon).length === 2 && !wentDown) {
      wentDown = true;
      daemon.state.immichUp = false;
    }
    return request(body);
  };

  const result = await rebuilder.run();

  assert.equal(result.stopped, "unavailable");
  assert.equal(uploads(daemon).length, 2, "no more images are sent while Immich is down");
  assert.equal(daemon.left().length, 6);
  assert.equal(timers.pending.length, 1);

  daemon.state.immichUp = true;
  await timers.fire();
  assert.deepEqual(daemon.left(), []);
});

test("switching Visual Search off during the rebuild stops it cleanly", async () => {
  const { daemon, make, timers } = await setup(["a", "b", "c", "d"]);
  const request = daemon.request;
  daemon.request = async (body) => {
    if (body.op === "upload_blob" && uploads(daemon).length === 2) daemon.state.enabled = false;
    return request(body);
  };
  const result = await make({ batchSize: 3 }).run();
  assert.equal(result.stopped, "disabled");
  assert.equal(timers.pending.length, 0);
});

test("after a restart a new rebuilder carries on with what is left", async () => {
  const { daemon, make } = await setup(["a", "b", "c", "d"]);
  // An earlier Thunderbird session rebuilt half before it closed.
  daemon.state.images.forEach((i, h) => {
    if (i.sighting.filename < "c") i.needs = false;
  });

  await make().run();

  assert.deepEqual(daemon.left(), []);
  assert.deepEqual(uploads(daemon).map((u) => u.hash).length, 2, "only the images left are sent");
});

test("an image whose message cannot be found is skipped and the rest carry on", async () => {
  const { daemon, make, hashOf } = await setup(["a", "b", "c"], { gone: ["b"] });
  const result = await make({ batchSize: 1 }).run();
  assert.deepEqual(daemon.left(), [hashOf["b.png"]]);
  assert.equal(result.embedded, 2);
  assert.equal(result.skipped.length, 1);
  assert.equal(result.skipped[0].hash, hashOf["b.png"]);
  assert.match(result.skipped[0].error, /cannot find the message/);
  assert.equal(result.stopped, null, "the pass ends rather than retrying for ever");
});

test("a paused queue stops the rebuild, and it tries again later", async () => {
  const { daemon, make, timers } = await setup(["a"], { daemonOptions: { paused: true } });
  const result = await make().run();
  assert.equal(result.stopped, "paused");
  assert.equal(uploads(daemon).length, 0);
  assert.equal(timers.pending.length, 1);
});

test("running the rebuild while it is already running does not start a second", async () => {
  const { daemon, make } = await setup(["a", "b"]);
  const rebuilder = make();
  const [first, second] = await Promise.all([rebuilder.run(), rebuilder.run()]);
  assert.equal(first.embedded, 2);
  assert.equal(second, null);
  assert.equal(uploads(daemon).length, 2);
});

test("losing the native host stops the rebuild", async () => {
  const { daemon, make } = await setup(["a", "b"]);
  const request = daemon.request;
  daemon.request = async (body) => {
    if (body.op === "upload_blob") {
      throw new DaemonError("unavailable", "the native host disconnected");
    }
    return request(body);
  };
  await assert.rejects(make().run(), /native host/);
});

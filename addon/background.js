// DocHound background script: wires Thunderbird events to the indexing core
// and holds the native port to the shim. Listeners are registered at the top
// level so the event page wakes for them.

import { connectDaemon } from "./core/daemon-client.js";
import { hostProblem, hostProblemLabel, setupHelp } from "./core/host-help.js";
import { createIndexer } from "./core/indexer.js";
import { badgeFor, createJobActions, createStatusPoller } from "./core/jobs.js";
import { createNewMailWatcher } from "./core/new-mail.js";
import { createMessageOpener } from "./core/open-message.js";
import { createProgressTracker, progressBadge, progressLabel } from "./core/progress.js";
import { createEmbeddingRebuilder } from "./core/rebuild.js";

const NATIVE_HOST = "dochound";
const MENU_INDEX = "dochound-index";
const MENU_INDEX_FOLDER = "dochound-index-folder";
const SEARCH_PAGE = "search/search.html";

let daemon = null;

/** The connection to the native host, reconnecting after a disconnect. */
function getDaemon() {
  if (!daemon || daemon.closed) {
    daemon = connectDaemon(browser.runtime.connectNative(NATIVE_HOST));
  }
  return daemon;
}

const daemonApi = { request: (body) => getDaemon().request(body) };

const indexer = createIndexer({
  messages: browser.messages,
  accounts: browser.accounts,
  daemon: daemonApi,
});


/** The last Status the daemon sent, for the badge's title. */
let lastStatus = null;

/** Why the native host cannot be reached, or null while it answers. */
let hostState = null;

/** The host problem and how to fix it, as the search tab shows them. */
async function hostInfo() {
  if (!hostState) return { problem: null, help: null };
  const platform = await browser.runtime.getPlatformInfo();
  return { problem: hostState, help: setupHelp(platform, browser.runtime.getManifest().version) };
}

/**
 * Records whether the native host can be reached, after any request that
 * reached it or failed to. Updates the badge and the search tab when that
 * changes. Returns the problem, or null.
 */
function noteHost(error) {
  const problem = error ? hostProblem(error) : null;
  if (error && !problem) return null; // The daemon answered with an error of its own.
  if (JSON.stringify(problem) === JSON.stringify(hostState)) return problem;
  hostState = problem;
  renderBadge().catch((e) => console.warn("DocHound: badge:", e));
  hostInfo()
    .then((info) => tellSearchTab({ type: "host", ...info }))
    .catch((e) => console.warn("DocHound: setup help:", e));
  return problem;
}

/** Passes a message to any open search tab. */
function tellSearchTab(message) {
  browser.runtime.sendMessage(message).catch(() => {
    // No search tab is open.
  });
}

// How far the indexing run has got, on the badge and in the search tab.
const progress = createProgressTracker({
  onChange: (state) => {
    renderBadge().catch((e) => console.warn("DocHound: badge:", e));
    tellSearchTab({ type: "indexing", state });
  },
});

/**
 * The toolbar badge: while a run walks a folder, how far it has got;
 * otherwise the Jobs still to do, or "!" for failed Jobs or a run that
 * stopped. The title has the run's line above the Job counts.
 */
async function renderBadge() {
  const state = progress.state();
  const jobs = lastStatus ? badgeFor(lastStatus) : { text: "", title: "DocHound" };
  let text = jobs.text;
  if (state.current) text = progressBadge(state.current);
  else if (state.last?.error && !text) text = "!";
  const line = progressLabel(state);
  if (hostState) {
    // Nothing else works until the host is installed or fixed.
    await browser.action.setBadgeText({ text: "!" });
    await browser.action.setTitle({ title: `DocHound: ${hostProblemLabel(hostState)}\nOpen DocHound to see how to fix it.` });
    await browser.action.setBadgeBackgroundColor({ color: "#c5221f" });
    return;
  }
  await browser.action.setBadgeText({ text });
  await browser.action.setTitle({ title: line ? `DocHound: ${line}\n${jobs.title}` : jobs.title });
  await browser.action.setBadgeBackgroundColor({ color: text === "!" ? "#c5221f" : "#3367d6" });
}

/** Shows Status on the toolbar badge and passes it to any open search tab. */
async function showStatus(status) {
  lastStatus = status;
  noteHost(null);
  await renderBadge();
  tellSearchTab({ type: "status", status });
}

const statusPoller = createStatusPoller({
  daemon: daemonApi,
  onStatus: (status) => {
    showStatus(status).catch((e) => console.warn("DocHound: badge:", e));
    rebuildIfNeeded(status);
  },
  onError: (e) => {
    noteHost(e);
    console.warn("DocHound: cannot read the daemon's status:", e.message);
  },
});

const opener = createMessageOpener({
  accounts: browser.accounts,
  folders: browser.folders,
  messages: browser.messages,
  messageDisplay: browser.messageDisplay,
  daemon: daemonApi,
});

// Retry and re-extract find the message the way Open Message does.
const jobActions = createJobActions({ messages: browser.messages, locate: opener.locate, daemon: daemonApi });

// Rebuilds image embeddings after a model change, and fills in images
// indexed while Visual Search was off, a few at a time while Thunderbird
// is open (ADR-0003). Its Status checks keep the badge and search tab live.
const rebuilder = createEmbeddingRebuilder({
  daemon: daemonApi,
  messages: browser.messages,
  locate: opener.locate,
  onProgress: (status) => showStatus(status).catch((e) => console.warn("DocHound: badge:", e)),
});

function rebuildEmbeddings() {
  rebuilder
    .run()
    .then((result) => {
      if (!result) return;
      for (const s of result.skipped) console.warn(`DocHound: cannot embed ${s.filename} again: ${s.error}`);
      if (result.embedded || result.stopped) {
        console.info(
          `DocHound: embedding rebuild: ${result.embedded} images sent` +
            (result.stopped ? `, stopped (${result.stopped})` : ""),
        );
      }
    })
    .catch((e) => console.warn("DocHound: embedding rebuild stopped:", e.message));
}

/** Starts a rebuild when Status says one is due and Visual Search can do it. */
function rebuildIfNeeded(status) {
  if (status?.visual?.rebuild && status.visual.state === "available") rebuildEmbeddings();
}

/**
 * Runs one indexing action and reports its progress on the toolbar button
 * and in the search tab. Runs one at a time, so a second click waits rather
 * than interleaving uploads. `action(onProgress)` gets the indexer's
 * progress callback; `messageCount`, a number or a promise of one, is how
 * many messages the run will walk, when known.
 */
let running = Promise.resolve();
function runIndexing(what, action, messageCount = null) {
  progress.queued();
  running = running.then(async () => indexAndReport(what, action, await messageCount));
  return running;
}

/** How many messages a folder holds, or null if Thunderbird won't say. */
async function messageCountOf(folder) {
  try {
    const info = await browser.folders.getFolderInfo(folder.id);
    return info.totalMessageCount ?? null;
  } catch (e) {
    console.warn(`DocHound: cannot count the messages in ${folder.name ?? folder.path}:`, e.message);
    return null;
  }
}

async function indexAndReport(what, action, messageCount) {
  progress.start(what, messageCount);
  let total;
  try {
    total = await action((totals) => progress.update(totals));
  } catch (e) {
    console.error(`DocHound: indexing ${what} stopped:`, e);
    progress.finish({ error: e.message });
    return;
  }
  progress.finish({ totals: total });
  for (const f of total.failed) console.warn(`DocHound: ${f.filename}: ${f.error}`);
  console.info(
    `DocHound: ${what}: ${total.sightings} attachments in ${total.messages} messages, ` +
      `${total.skipped} skipped, ${total.uploaded} sent for extraction, ${total.failed.length} could not be read`,
  );
  if (total.listedEmpty) {
    console.warn(
      `DocHound: ${what}: Thunderbird listed no messages, but the Index has attachments there; ` +
        `the folder may not be synced yet, so nothing was removed. Re-index it once it has synced.`,
    );
  } else if (total.removed) {
    const { locations, sightings, blobs } = total.removed;
    const s = total.stillSkipped;
    console.info(
      `DocHound: ${what}: removed ${locations} Locations of messages no longer there ` +
        `(${sightings} attachments, ${blobs} no longer searchable); ` +
        `still skipped: ${s.encrypted} encrypted, ${s.too_large} too large, ${s.excluded_file_type} excluded`,
    );
  }
  // The badge now follows the Jobs this queued.
  await statusPoller.kick();
}

function openSearchTab() {
  return browser.tabs.create({ url: SEARCH_PAGE });
}

browser.runtime.onInstalled.addListener(({ reason }) => {
  browser.menus.create({ id: MENU_INDEX, title: "Index with DocHound", contexts: ["message_list"] });
  browser.menus.create({ id: MENU_INDEX_FOLDER, title: "Index folder", contexts: ["folder_pane"] });
  // A first install without the native host opens the search tab, which
  // says how to install it.
  getDaemon()
    .request({ op: "status" })
    .then((status) => showStatus(status))
    .catch((e) => {
      if (noteHost(e)?.missing && reason === "install") openSearchTab();
    });
});

// Show Jobs a daemon kept working on while Thunderbird was closed, and
// carry on with any embedding rebuild.
browser.runtime.onStartup.addListener(() => {
  statusPoller.kick();
  rebuildEmbeddings();
});

/** Folders that hold their own messages; virtual, unified and tag folders only mirror others. */
function isRealFolder(folder) {
  return !folder.isVirtual && !folder.isUnified && !folder.isTag;
}

browser.menus.onClicked.addListener((info) => {
  if (info.menuItemId === MENU_INDEX && info.selectedMessages) {
    runIndexing("selected messages", (onProgress) => indexer.indexList(info.selectedMessages, { onProgress }));
  }
  if (info.menuItemId === MENU_INDEX_FOLDER) {
    for (const folder of (info.selectedFolders ?? []).filter(isRealFolder)) {
      runIndexing(
        folder.name ?? folder.path,
        (onProgress) => indexer.indexFolder(folder, { onProgress }),
        messageCountOf(folder),
      );
    }
  }
});

/**
 * Keeps the Index in step with deletes and moves made while Thunderbird
 * runs. Queued behind any indexing, so a message indexed and then moved is
 * moved in that order.
 */
function runCleanup(what, action) {
  running = running.then(async () => {
    try {
      const total = await action();
      for (const f of total.failed) console.warn(`DocHound: ${what}: ${f.filename}: ${f.error}`);
    } catch (e) {
      console.warn(`DocHound: ${what} stopped:`, e.message);
    }
  });
  return running;
}

// A permanent delete. Deleting to Trash arrives as a move.
browser.messages.onDeleted.addListener((list) => {
  runCleanup("deleted messages", () => indexer.removeMessages(list)).then(() => statusPoller.kick());
});

browser.messages.onMoved.addListener((before, after) => {
  runCleanup("moved messages", () => indexer.moveMessages(before, after)).then(() => statusPoller.kick());
});

browser.action.onClicked.addListener(openSearchTab);

// New mail, for each Account opted in. Thunderbird's default (no
// monitorAllFolders) watches the Inbox and the ordinary folders that
// filters file new mail into, but not Junk, Trash, Sent, Drafts and other
// special folders: those don't hold newly received mail worth indexing.
const newMail = createNewMailWatcher({
  messages: browser.messages,
  accounts: browser.accounts,
  daemon: daemonApi,
  indexer,
  run: (action) => runIndexing("new mail", action),
});
browser.messages.onNewMailReceived.addListener((folder, list) => {
  newMail.onNewMail(folder, list).catch((e) => console.warn("DocHound: cannot index new mail:", e.message));
});

/** Runs a request that may queue or start Jobs, then follows them on the badge. */
async function thenFollowJobs(promise) {
  const reply = await promise;
  statusPoller.kick();
  return reply;
}

// Requests from the search page.
browser.runtime.onMessage.addListener((message) => {
  switch (message?.type) {
    case "text_search":
      return getDaemon().request({
        op: "text_search",
        query: message.query,
        filters: message.filters ?? {},
        offset: message.offset ?? 0,
        limit: message.limit ?? 20,
      });
    case "visual_search":
      return getDaemon().request({
        op: "visual_search",
        description: message.description,
        filters: message.filters ?? {},
        offset: message.offset ?? 0,
        limit: message.limit ?? 20,
      });
    case "update_immich_settings":
      // A new model, or switching Visual Search on, may start a rebuild.
      return getDaemon()
        .request({ op: "update_settings", immich: message.immich })
        .then((reply) => {
          rebuildEmbeddings();
          return reply;
        });
    case "open_message":
      return opener.open(message.sighting);
    case "list_sightings":
      return getDaemon().request({
        op: "list_sightings",
        hash: message.hash,
        filters: message.filters ?? {},
        offset: message.offset ?? 1,
        limit: message.limit ?? 20,
      });
    case "indexing_progress":
      return Promise.resolve(progress.state());
    case "status":
      return getDaemon()
        .request({ op: "status" })
        .then((status) => {
          noteHost(null);
          if (status.jobs.queued || status.jobs.extracting) statusPoller.kick();
          rebuildIfNeeded(status);
          return status;
        })
        .catch((e) => {
          noteHost(e);
          throw e;
        });
    case "host":
      return hostInfo();
    case "get_settings":
      return getDaemon().request({ op: "get_settings" });
    case "update_jobs_settings":
      // Only the Job queue settings and OCR languages are changed here.
      return thenFollowJobs(
        getDaemon().request({
          op: "update_settings",
          paused: message.paused,
          concurrency: message.concurrency,
          ocr_languages: message.ocr_languages,
        }),
      );
    case "update_skip_settings": {
      // Only the skip settings and per-Account opt-ins are changed here.
      const { max_attachment_size, file_types_allowed, file_types_denied, accounts } = message.update ?? {};
      return getDaemon()
        .request({ op: "update_settings", max_attachment_size, file_types_allowed, file_types_denied, accounts })
        .then(() => getDaemon().request({ op: "get_settings" }));
    }
    case "retry_job":
      return thenFollowJobs(jobActions.resend(message.target, { forceOcr: false }));
    case "reextract":
      return thenFollowJobs(jobActions.resend(message.target, { forceOcr: true }));
    default:
      return undefined;
  }
});

// DocHound background script: wires Thunderbird events to the indexing core
// and holds the native port to the shim. Listeners are registered at the top
// level so the event page wakes for them.

import { connectDaemon } from "./core/daemon-client.js";
import { createIndexer } from "./core/indexer.js";
import { badgeFor, createJobActions, createStatusPoller } from "./core/jobs.js";
import { createNewMailWatcher } from "./core/new-mail.js";
import { createMessageOpener } from "./core/open-message.js";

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


/** Shows Status on the toolbar badge and passes it to any open search tab. */
async function showStatus(status) {
  const { text, title } = badgeFor(status);
  await browser.action.setBadgeText({ text });
  await browser.action.setTitle({ title });
  await browser.action.setBadgeBackgroundColor({ color: text === "!" ? "#c5221f" : "#3367d6" });
  browser.runtime.sendMessage({ type: "status", status }).catch(() => {
    // No search tab is open.
  });
}

const statusPoller = createStatusPoller({
  daemon: daemonApi,
  onStatus: (status) => showStatus(status).catch((e) => console.warn("DocHound: badge:", e)),
  onError: (e) => console.warn("DocHound: cannot read the daemon's status:", e.message),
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

/**
 * Runs one indexing action and reports it on the toolbar button. Runs one
 * at a time, so a second click waits rather than interleaving uploads.
 */
let running = Promise.resolve();
function runIndexing(what, action) {
  running = running.then(() => indexAndReport(what, action));
  return running;
}

async function indexAndReport(what, action) {
  await browser.action.setBadgeText({ text: "…" });
  let total;
  try {
    total = await action();
  } catch (e) {
    console.error(`DocHound: indexing ${what} stopped:`, e);
    await browser.action.setBadgeText({ text: "!" });
    await browser.action.setTitle({ title: `DocHound: indexing ${what} stopped: ${e.message}` });
    return;
  }
  for (const f of total.failed) console.warn(`DocHound: ${f.filename}: ${f.error}`);
  console.info(
    `DocHound: ${what}: ${total.sightings} attachments in ${total.messages} messages, ` +
      `${total.skipped} skipped, ${total.uploaded} sent for extraction, ${total.failed.length} could not be read`,
  );
  // The badge now follows the Jobs this queued.
  await statusPoller.kick();
}

function openSearchTab() {
  return browser.tabs.create({ url: SEARCH_PAGE });
}

browser.runtime.onInstalled.addListener(() => {
  browser.menus.create({ id: MENU_INDEX, title: "Index with DocHound", contexts: ["message_list"] });
  browser.menus.create({ id: MENU_INDEX_FOLDER, title: "Index folder", contexts: ["folder_pane"] });
});

// Show Jobs a daemon kept working on while Thunderbird was closed.
browser.runtime.onStartup.addListener(() => statusPoller.kick());

/** Folders that hold their own messages; virtual, unified and tag folders only mirror others. */
function isRealFolder(folder) {
  return !folder.isVirtual && !folder.isUnified && !folder.isTag;
}

browser.menus.onClicked.addListener((info) => {
  if (info.menuItemId === MENU_INDEX && info.selectedMessages) {
    runIndexing("selected messages", () => indexer.indexList(info.selectedMessages));
  }
  if (info.menuItemId === MENU_INDEX_FOLDER) {
    for (const folder of (info.selectedFolders ?? []).filter(isRealFolder)) {
      runIndexing(folder.name ?? folder.path, () => indexer.indexFolder(folder));
    }
  }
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
      return getDaemon().request({ op: "update_settings", immich: message.immich });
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
    case "status":
      return getDaemon().request({ op: "status" }).then((status) => {
        if (status.jobs.queued || status.jobs.extracting) statusPoller.kick();
        return status;
      });
    case "get_settings":
      return getDaemon().request({ op: "get_settings" });
    case "update_jobs_settings":
      // Only the Job queue settings are changed from the search tab.
      return thenFollowJobs(
        getDaemon().request({ op: "update_settings", paused: message.paused, concurrency: message.concurrency }),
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

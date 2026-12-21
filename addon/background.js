// DocHound background script: wires Thunderbird events to the indexing core
// and holds the native port to the shim. Listeners are registered at the top
// level so the event page wakes for them.

import { connectDaemon } from "./core/daemon-client.js";
import { createIndexer } from "./core/indexer.js";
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

const indexer = createIndexer({
  messages: browser.messages,
  accounts: browser.accounts,
  daemon: { request: (body) => getDaemon().request(body) },
});

const opener = createMessageOpener({
  accounts: browser.accounts,
  folders: browser.folders,
  messages: browser.messages,
  messageDisplay: browser.messageDisplay,
  daemon: { request: (body) => getDaemon().request(body) },
});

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
  // TODO(#5): replace with the status badge driven by Job counts.
  await browser.action.setBadgeText({ text: total.failed.length ? "!" : "" });
  await browser.action.setTitle({
    title: `DocHound: ${what}: ${total.indexed} of ${total.sightings} attachments indexed ` +
      `from ${total.messages} messages, ${total.uploaded} sent` +
      (total.failed.length ? `, ${total.failed.length} failed (see the error console)` : ""),
  });
}

function openSearchTab() {
  return browser.tabs.create({ url: SEARCH_PAGE });
}

browser.runtime.onInstalled.addListener(() => {
  browser.menus.create({ id: MENU_INDEX, title: "Index with DocHound", contexts: ["message_list"] });
  browser.menus.create({ id: MENU_INDEX_FOLDER, title: "Index folder", contexts: ["folder_pane"] });
});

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

// Requests from the search page.
browser.runtime.onMessage.addListener((message) => {
  if (message?.type === "text_search") {
    return getDaemon().request({
      op: "text_search",
      query: message.query,
      filters: message.filters ?? {},
      offset: message.offset ?? 0,
      limit: message.limit ?? 20,
    });
  }
  if (message?.type === "open_message") {
    return opener.open(message.sighting);
  }
  if (message?.type === "list_sightings") {
    return getDaemon().request({
      op: "list_sightings",
      hash: message.hash,
      filters: message.filters ?? {},
      offset: message.offset ?? 1,
      limit: message.limit ?? 20,
    });
  }
  return undefined;
});

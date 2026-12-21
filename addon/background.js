// DocHound background script: wires Thunderbird events to the indexing core
// and holds the native port to the shim. Listeners are registered at the top
// level so the event page wakes for them.

import { connectDaemon } from "./core/daemon-client.js";
import { createIndexer } from "./core/indexer.js";

const NATIVE_HOST = "dochound";
const MENU_INDEX = "dochound-index";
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

/** Every message in a MessageList, following its continuation pages. */
async function* allMessages(list) {
  let page = list;
  for (;;) {
    yield* page.messages;
    if (!page.id) return;
    page = await browser.messages.continueList(page.id);
  }
}

async function indexSelected(selectedMessages) {
  const total = { messages: 0, sightings: 0, indexed: 0, failed: 0 };
  await browser.action.setBadgeText({ text: "…" });
  try {
    for await (const header of allMessages(selectedMessages)) {
      const summary = await indexer.indexMessage(header);
      total.messages++;
      total.sightings += summary.sightings;
      total.indexed += summary.indexed;
      total.failed += summary.failed.length;
      for (const f of summary.failed) console.warn(`DocHound: ${f.filename}: ${f.error}`);
    }
  } catch (e) {
    console.error("DocHound: indexing stopped:", e);
    total.failed++;
  }
  // TODO(#5): replace with the status badge driven by Job counts.
  await browser.action.setBadgeText({ text: total.failed ? "!" : "" });
  await browser.action.setTitle({
    title: `DocHound: ${total.indexed} of ${total.sightings} attachments indexed from ${total.messages} messages` +
      (total.failed ? `, ${total.failed} failed (see the error console)` : ""),
  });
}

function openSearchTab() {
  return browser.tabs.create({ url: SEARCH_PAGE });
}

browser.runtime.onInstalled.addListener(() => {
  browser.menus.create({ id: MENU_INDEX, title: "Index with DocHound", contexts: ["message_list"] });
});

browser.menus.onClicked.addListener((info) => {
  if (info.menuItemId === MENU_INDEX && info.selectedMessages) indexSelected(info.selectedMessages);
});

browser.action.onClicked.addListener(openSearchTab);

// Requests from the search page.
browser.runtime.onMessage.addListener((message) => {
  if (message?.type === "text_search") {
    return getDaemon().request({
      op: "text_search",
      query: message.query,
      offset: message.offset ?? 0,
      limit: message.limit ?? 20,
    });
  }
  return undefined;
});

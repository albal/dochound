// The DocHound search tab: runs Text Search and opens the matching message.

import { accountKey } from "../core/indexer.js";
import { buildFilters, folderPaths, othersLabel } from "../core/search-request.js";

const PAGE_SIZE = 20;

const MATCH_START = "\u0002";
const MATCH_END = "\u0003";

const form = document.getElementById("search-form");
const queryInput = document.getElementById("query");
const status = document.getElementById("status");
const list = document.getElementById("results");
const cardTemplate = document.getElementById("result-card");
const otherTemplate = document.getElementById("other-sighting");
const moreButton = document.getElementById("more");
const accountSelect = document.getElementById("filter-account");
const folderList = document.getElementById("folder-paths");

/** Folder paths by Account key, for the folder filter's suggestions. */
const foldersByAccount = new Map();

/** The query and filters of the search on screen, and where its next page starts. */
let current = null;

/** Fills `el` with the snippet, turning match markers into <mark> elements. */
function renderSnippet(el, snippet) {
  el.replaceChildren();
  for (const [i, part] of snippet.split(new RegExp(`[${MATCH_START}${MATCH_END}]`)).entries()) {
    if (!part) continue;
    if (i % 2 === 1) {
      const mark = document.createElement("mark");
      mark.textContent = part;
      el.append(mark);
    } else {
      el.append(part);
    }
  }
}

function describeMessage(s) {
  const date = s.date ? new Date(s.date).toLocaleDateString() : "";
  return [s.subject || "(no subject)", s.author, date].filter(Boolean).join(" · ");
}

async function openMessage(result, button) {
  try {
    // TODO(#8): try each Location, and fall back to a header search for a
    // Synthetic Message-ID.
    await browser.messageDisplay.open({ headerMessageId: result.sighting.message_id, location: "tab", active: true });
  } catch (e) {
    button.disabled = true;
    button.textContent = "Message not found";
    console.warn("DocHound: cannot open message:", e);
  }
}

// How the text was extracted, as shown on the card, e.g. "OCR (ocrmypdf, eng+deu)".
function describeMethod({ method, language }) {
  if (!method) return "";
  if (method === "pdftotext") return "PDF text";
  return `OCR (${[method, language].filter(Boolean).join(", ")})`;
}

function renderOther(result, sighting) {
  const item = otherTemplate.content.firstElementChild.cloneNode(true);
  item.querySelector(".message").textContent = describeMessage(sighting);
  item.querySelector(".folders").textContent = sighting.folders.join(", ");
  const open = item.querySelector(".open");
  open.addEventListener("click", () => openMessage({ ...result, sighting }, open));
  return item;
}

/** Fills a card's expander with the other matching Sightings, a page at a time. */
function wireOthers(card, result, filters) {
  const details = card.querySelector(".others");
  if (!result.other_sightings) return;
  details.hidden = false;
  details.querySelector("summary").textContent = othersLabel(result.other_sightings);
  const list = details.querySelector(".others-list");
  const more = details.querySelector(".others-more");
  let next = 1; // The first matching Sighting is the one on the card.
  const load = async () => {
    more.disabled = true;
    try {
      const reply = await browser.runtime.sendMessage({
        type: "list_sightings", hash: result.hash, filters, offset: next, limit: PAGE_SIZE,
      });
      list.append(...reply.sightings.map((s) => renderOther(result, s)));
      next = reply.next_offset;
      more.hidden = !reply.has_more;
    } catch (e) {
      more.hidden = true;
      list.append(Object.assign(document.createElement("li"), { textContent: `Cannot list them: ${e.message}` }));
    } finally {
      more.disabled = false;
    }
  };
  details.addEventListener("toggle", () => {
    if (details.open && !list.childElementCount) load();
  });
  more.addEventListener("click", load);
}

function renderResult(result, filters) {
  const card = cardTemplate.content.firstElementChild.cloneNode(true);
  card.querySelector(".filename").textContent = result.filename;
  card.querySelector(".method").textContent = describeMethod(result);
  renderSnippet(card.querySelector(".snippet"), result.snippet.replaceAll("\f", ""));
  card.querySelector(".message").textContent = describeMessage(result.sighting);
  const open = card.querySelector(".open");
  open.addEventListener("click", () => openMessage(result, open));
  wireOthers(card, result, filters);
  return card;
}

function currentFilters() {
  const value = (id) => document.getElementById(id).value;
  return buildFilters({
    sender: value("filter-sender"),
    dateFrom: value("filter-date-from"),
    dateTo: value("filter-date-to"),
    fileType: value("filter-file-type"),
    account: value("filter-account"),
    folder: value("filter-folder"),
  });
}

function showStatus() {
  const n = list.childElementCount;
  status.textContent = n
    ? `${n} result${n === 1 ? "" : "s"}${current.next != null ? ", more available" : ""}`
    : "No attachments match.";
}

/** Fetches the next page of the current search and appends it. */
async function loadPage() {
  const search = current;
  moreButton.disabled = true;
  try {
    const reply = await browser.runtime.sendMessage({
      type: "text_search", query: search.query, filters: search.filters, offset: search.next, limit: PAGE_SIZE,
    });
    if (search !== current) return; // A newer search replaced this one.
    list.append(...reply.results.map((r) => renderResult(r, search.filters)));
    search.next = reply.has_more ? reply.next_offset : null;
    moreButton.hidden = search.next == null;
    showStatus();
  } catch (e) {
    if (search === current) status.textContent = `Search failed: ${e.message}`;
  } finally {
    moreButton.disabled = false;
  }
}

form.addEventListener("submit", (event) => {
  event.preventDefault();
  const query = queryInput.value.trim();
  if (!query) return;
  current = { query, filters: currentFilters(), next: 0 };
  status.textContent = "Searching…";
  list.replaceChildren();
  moreButton.hidden = true;
  loadPage();
});

moreButton.addEventListener("click", loadPage);

/** Suggests the folders of the chosen Account (or of all) for the folder filter. */
function suggestFolders() {
  const chosen = accountSelect.value;
  const paths = chosen ? foldersByAccount.get(chosen) ?? [] : [...new Set([...foldersByAccount.values()].flat())];
  folderList.replaceChildren(...paths.map((path) => Object.assign(document.createElement("option"), { value: path })));
}

async function loadAccounts() {
  try {
    for (const account of await browser.accounts.list(true)) {
      const key = accountKey(account);
      foldersByAccount.set(key, folderPaths(account));
      accountSelect.append(Object.assign(document.createElement("option"), { value: key, textContent: account.name }));
    }
  } catch (e) {
    console.warn("DocHound: cannot list accounts:", e);
  }
  suggestFolders();
}

accountSelect.addEventListener("change", suggestFolders);
loadAccounts();

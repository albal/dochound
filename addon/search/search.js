// The DocHound search tab: runs Text Search or Visual Search and opens the
// matching message.

import { hostProblemLabel } from "../core/host-help.js";
import { accountKey } from "../core/indexer.js";
import { describeSkipped, ocrLanguagesText, ocrLanguagesUpdate } from "../core/jobs.js";
import { newMailUpdate } from "../core/new-mail.js";
import { progressLabel } from "../core/progress.js";
import { buildFilters, folderPaths, othersLabel } from "../core/search-request.js";
import { immichUpdate, searchMessage, visualStatusText } from "../core/visual.js";
import { encryptedMailUpdate, EXTRACTABLE_TYPES, skipSettingsUpdate } from "../core/skips.js";

const PAGE_SIZE = 20;

const MATCH_START = "\u0002";
const MATCH_END = "\u0003";

const form = document.getElementById("search-form");
const queryInput = document.getElementById("query");
const status = document.getElementById("status");
const indexingProgress = document.getElementById("indexing-progress");
const list = document.getElementById("results");
const cardTemplate = document.getElementById("result-card");
const jobCounts = document.getElementById("job-counts");
const pauseButton = document.getElementById("pause");
const concurrencyInput = document.getElementById("concurrency");
const ocrForm = document.getElementById("ocr-form");
const ocrLanguagesInput = document.getElementById("ocr-languages");
const ocrError = document.getElementById("ocr-error");
const failedJobs = document.getElementById("failed-jobs");
const errorList = document.getElementById("error-list");
const errorTemplate = document.getElementById("error-item");
const otherTemplate = document.getElementById("other-sighting");
const moreButton = document.getElementById("more");
const skipCounts = document.getElementById("skip-counts");
const skipForm = document.getElementById("skip-form");
const maxSizeInput = document.getElementById("max-size");
const allowedInput = document.getElementById("types-allowed");
const deniedInput = document.getElementById("types-denied");
const encryptedAccounts = document.getElementById("encrypted-accounts");
const newMailAccounts = document.getElementById("new-mail-accounts");
const skipSettingsStatus = document.getElementById("skip-settings-status");
const accountSelect = document.getElementById("filter-account");
const folderList = document.getElementById("folder-paths");
const visualMode = document.getElementById("mode-visual");
const visualStatus = document.getElementById("visual-status");
const immichForm = document.getElementById("immich-form");
const immichError = document.getElementById("immich-error");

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
  let outcome;
  try {
    outcome = await browser.runtime.sendMessage({ type: "open_message", sighting: result.sighting });
  } catch (e) {
    console.warn("DocHound: cannot open message:", e);
    outcome = { opened: false };
  }
  if (!outcome.opened) {
    button.disabled = true;
    button.textContent = "Message not found";
  }
}

// How the text was extracted, as shown on the card, e.g. "OCR (ocrmypdf, eng+deu)".
function describeMethod({ method, language }) {
  if (!method) return "";
  if (method === "pdftotext") return "PDF text";
  return `OCR (${[method, language].filter(Boolean).join(", ")})`;
}

/**
 * Sends the Blob again for a retry or a forced re-extraction, showing
 * progress on the button. `target` is `{hash, sighting}`.
 */
async function resend(type, target, button, doneText) {
  const label = button.textContent;
  button.disabled = true;
  button.textContent = "Sending…";
  try {
    await browser.runtime.sendMessage({ type, target });
    button.textContent = doneText;
  } catch (e) {
    button.textContent = label;
    button.disabled = false;
    button.title = e.message;
    status.textContent = `${label} failed: ${e.message}`;
  }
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
  if (result.score != null) {
    // A Visual Search result: ranked by picture, so there is no snippet.
    card.querySelector(".method").textContent = `similarity ${result.score.toFixed(3)}`;
    card.querySelector(".snippet").hidden = true;
  } else {
    card.querySelector(".method").textContent = describeMethod(result);
    renderSnippet(card.querySelector(".snippet"), result.snippet.replaceAll("\f", ""));
  }
  card.querySelector(".message").textContent = describeMessage(result.sighting);
  const open = card.querySelector(".open");
  open.addEventListener("click", () => openMessage(result, open));
  const reextract = card.querySelector(".reextract");
  reextract.addEventListener("click", () =>
    resend("reextract", { hash: result.hash, sighting: result.sighting }, reextract, "Queued for OCR"),
  );
  wireOthers(card, result, filters);
  return card;
}

// Indexing status: live Job counts, pause and resume, concurrency, and
// failed Jobs with a Retry button.

let paused = false;

/** Shows whether Visual Search can be used, and offers the Visual mode only then. */
function renderVisual(visual) {
  const { text, usable } = visualStatusText(visual);
  visualStatus.textContent = text;
  visualMode.disabled = !usable;
  if (!usable && visualMode.checked) form.elements.mode.value = "text";
}

function renderStatus({ jobs, paused: isPaused, recent_errors: errors, skipped, visual }) {
  paused = isPaused;
  renderVisual(visual);
  const skips = describeSkipped(skipped);
  skipCounts.hidden = !skips;
  skipCounts.textContent = skips ? `Skipped attachments: ${skips}` : "";
  const unreadable = jobs.failed_permanently ?? 0;
  jobCounts.textContent =
    `${jobs.queued} queued · ${jobs.extracting} extracting · ${jobs.indexed} indexed · ${jobs.failed} failed` +
    (unreadable ? ` (${unreadable} can't be read)` : "") +
    (paused ? " · paused" : "");
  pauseButton.textContent = paused ? "Resume indexing" : "Pause indexing";
  failedJobs.hidden = errors.length === 0;
  errorList.replaceChildren(
    ...errors.map((job) => {
      const item = errorTemplate.content.firstElementChild.cloneNode(true);
      item.querySelector(".filename").textContent = job.filename || job.hash.slice(0, 12);
      item.querySelector(".error").textContent = job.error;
      const retry = item.querySelector(".retry");
      if (job.permanent) {
        // The same bytes will always fail: nothing to retry.
        item.classList.add("permanent");
        item.title = "This attachment can't be read, so retrying won't help";
        retry.remove();
      } else if (job.sighting) {
        retry.addEventListener("click", () => resend("retry_job", { hash: job.hash, sighting: job.sighting }, retry, "Queued"));
      } else {
        retry.disabled = true;
        retry.title = "No message holds this attachment any more";
      }
      return item;
    }),
  );
}

async function refreshStatus() {
  try {
    renderStatus(await browser.runtime.sendMessage({ type: "status" }));
    const settings = await browser.runtime.sendMessage({ type: "get_settings" });
    concurrencyInput.value = settings.concurrency;
    if (!ocrForm.contains(document.activeElement)) ocrLanguagesInput.value = ocrLanguagesText(settings.ocr_languages);
    if (settings.immich && !immichForm.contains(document.activeElement)) {
      document.getElementById("immich-enabled").checked = settings.immich.enabled;
      document.getElementById("immich-endpoint").value = settings.immich.endpoint;
      document.getElementById("immich-model").value = settings.immich.model;
    }
    renderSkipSettings(settings);
  } catch (e) {
    jobCounts.textContent = `Cannot reach the DocHound daemon: ${e.message}`;
  }
  refreshHost();
}

async function updateJobSettings(change) {
  try {
    await browser.runtime.sendMessage({ type: "update_jobs_settings", ...change });
    await refreshStatus();
  } catch (e) {
    jobCounts.textContent = `Cannot change indexing settings: ${e.message}`;
  }
}

immichForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  immichError.textContent = "";
  const immich = immichUpdate({
    enabled: document.getElementById("immich-enabled").checked,
    endpoint: document.getElementById("immich-endpoint").value,
    model: document.getElementById("immich-model").value,
  });
  try {
    await browser.runtime.sendMessage({ type: "update_immich_settings", immich });
    visualStatus.textContent = "Checking Immich…";
    await refreshStatus();
  } catch (e) {
    immichError.textContent = e.message;
  }
});

pauseButton.addEventListener("click", () => updateJobSettings({ paused: !paused }));
concurrencyInput.addEventListener("change", () => {
  const n = Number(concurrencyInput.value);
  if (Number.isInteger(n) && n >= 1) updateJobSettings({ concurrency: n });
});

ocrForm.addEventListener("submit", (event) => {
  event.preventDefault();
  ocrError.textContent = "";
  let update;
  try {
    update = ocrLanguagesUpdate(ocrLanguagesInput.value);
  } catch (e) {
    ocrError.textContent = e.message;
    return;
  }
  ocrLanguagesInput.blur();
  updateJobSettings(update);
});

// What to skip: the size limit, file types and the per-Account opt-ins for
// new mail and encrypted mail.

/** Account keys and names, filled in by loadAccounts. */
const accountNames = new Map();
let skipSettings = null;

document.getElementById("types-hint").textContent =
  `File types are extensions separated by spaces or commas. DocHound can index ${EXTRACTABLE_TYPES.join(", ")}.`;

function renderSkipSettings(settings) {
  skipSettings = settings;
  if (document.activeElement?.form !== skipForm) {
    maxSizeInput.value = +(settings.max_attachment_size / (1024 * 1024)).toFixed(2);
    allowedInput.value = settings.file_types_allowed.join(" ");
    deniedInput.value = settings.file_types_denied.join(" ");
  }
  renderEncryptedAccounts();
}

function renderEncryptedAccounts() {
  if (!skipSettings) return;
  renderAccountOptIns(newMailAccounts, "new_mail", newMailUpdate);
  renderAccountOptIns(encryptedAccounts, "encrypted_mail", encryptedMailUpdate);
}

/** One checkbox per Account in `fieldset` for the opt-in `field`. */
function renderAccountOptIns(fieldset, field, update) {
  fieldset.querySelectorAll("label").forEach((l) => l.remove());
  for (const [key, name] of accountNames) {
    const box = Object.assign(document.createElement("input"), {
      type: "checkbox",
      checked: !!skipSettings.accounts?.[key]?.[field],
    });
    box.addEventListener("change", () => saveSkipSettings(update(key, box.checked)));
    const label = document.createElement("label");
    label.append(box, ` ${name} (${key})`);
    fieldset.append(label);
  }
}

async function saveSkipSettings(update) {
  skipSettingsStatus.textContent = "Saving…";
  try {
    renderSkipSettings(await browser.runtime.sendMessage({ type: "update_skip_settings", update }));
    skipSettingsStatus.textContent = "Saved.";
  } catch (e) {
    skipSettingsStatus.textContent = `Cannot save: ${e.message}`;
    if (skipSettings) renderSkipSettings(skipSettings);
  }
}

skipForm.addEventListener("submit", (event) => {
  event.preventDefault();
  let update;
  try {
    update = skipSettingsUpdate({ maxSizeMb: maxSizeInput.value, allowed: allowedInput.value, denied: deniedInput.value });
  } catch (e) {
    skipSettingsStatus.textContent = e.message;
    return;
  }
  document.activeElement?.blur();
  saveSkipSettings(update);
});

/** How far the indexing run has got, or how the last one ended. */
function renderIndexing(state) {
  const line = progressLabel(state);
  indexingProgress.hidden = !line;
  indexingProgress.textContent = line;
  indexingProgress.classList.toggle("stopped", Boolean(!state.current && state.last?.error));
}

/** Opens a web page in the user's browser, not in a Thunderbird tab. */
function openInBrowser(event) {
  event.preventDefault();
  browser.windows.openDefaultBrowser(event.currentTarget.href);
}

/** A link that opens in the user's browser. */
function webLink(url, text) {
  const link = document.createElement("a");
  link.href = url;
  link.textContent = text;
  link.addEventListener("click", openInBrowser);
  return link;
}

const hostHelp = document.getElementById("host-help");
document.getElementById("host-page").addEventListener("click", openInBrowser);

/**
 * When the native host cannot be reached: why, and the downloads and
 * commands that install it on this system.
 */
function renderHost({ problem, help }) {
  hostHelp.hidden = !problem;
  if (!problem) return;
  document.getElementById("host-problem").textContent = hostProblemLabel(problem);
  const reason = document.getElementById("host-reason");
  reason.hidden = help.supported;
  reason.textContent = help.reason ?? "";
  const steps = help.supported && problem.missing ? help.steps : [];
  document.getElementById("host-steps").replaceChildren(
    ...steps.map((step) => {
      const item = document.createElement("li");
      item.append(step.label);
      if (step.url) item.append(": ", webLink(step.url, step.file));
      if (step.command) {
        const code = document.createElement("code");
        code.textContent = step.command;
        item.append(code);
      }
      return item;
    }),
  );
  const page = document.getElementById("host-page");
  page.href = help.page;
  page.textContent = help.page;
}

function refreshHost() {
  browser.runtime
    .sendMessage({ type: "host" })
    .then(renderHost)
    .catch((e) => console.warn("DocHound: cannot read the native host's state:", e.message));
}

// The background page sends Status while Jobs are running, indexing
// progress while a run walks a folder, and whether the native host can be
// reached when that changes.
browser.runtime.onMessage.addListener((message) => {
  if (message?.type === "status") renderStatus(message.status);
  if (message?.type === "indexing") renderIndexing(message.state);
  if (message?.type === "host") renderHost(message);
});

refreshStatus();
browser.runtime
  .sendMessage({ type: "indexing_progress" })
  .then(renderIndexing)
  .catch((e) => console.warn("DocHound: cannot read indexing progress:", e.message));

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
    : current.mode === "visual" ? "No images to search yet." : "No attachments match.";
}

/** Fetches the next page of the current search and appends it. */
async function loadPage() {
  const search = current;
  moreButton.disabled = true;
  try {
    const reply = await browser.runtime.sendMessage(
      searchMessage(search.mode, search.query, search.filters, search.next, PAGE_SIZE),
    );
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
  current = { mode: form.elements.mode.value, query, filters: currentFilters(), next: 0 };
  status.textContent = "Searching…";
  list.replaceChildren();
  moreButton.hidden = true;
  loadPage();
});

moreButton.addEventListener("click", loadPage);

for (const radio of form.elements.mode) {
  radio.addEventListener("change", () => {
    queryInput.placeholder = form.elements.mode.value === "visual"
      ? "Describe the image, e.g. receipt on a wooden table"
      : "Search attachment text and filenames";
  });
}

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
      accountNames.set(key, account.name);
      accountSelect.append(Object.assign(document.createElement("option"), { value: key, textContent: account.name }));
    }
  } catch (e) {
    console.warn("DocHound: cannot list accounts:", e);
  }
  suggestFolders();
  renderEncryptedAccounts();
}

accountSelect.addEventListener("change", suggestFolders);
loadAccounts();

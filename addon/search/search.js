// The DocHound search tab: runs Text Search and opens the matching message.

const MATCH_START = "\u0002";
const MATCH_END = "\u0003";

const form = document.getElementById("search-form");
const queryInput = document.getElementById("query");
const status = document.getElementById("status");
const list = document.getElementById("results");
const cardTemplate = document.getElementById("result-card");
const jobCounts = document.getElementById("job-counts");
const pauseButton = document.getElementById("pause");
const concurrencyInput = document.getElementById("concurrency");
const failedJobs = document.getElementById("failed-jobs");
const errorList = document.getElementById("error-list");
const errorTemplate = document.getElementById("error-item");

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

function renderResult(result) {
  const card = cardTemplate.content.firstElementChild.cloneNode(true);
  card.querySelector(".filename").textContent = result.filename;
  card.querySelector(".method").textContent = describeMethod(result);
  renderSnippet(card.querySelector(".snippet"), result.snippet.replaceAll("\f", ""));
  card.querySelector(".message").textContent = describeMessage(result.sighting);
  const open = card.querySelector(".open");
  open.addEventListener("click", () => openMessage(result, open));
  const reextract = card.querySelector(".reextract");
  reextract.addEventListener("click", () =>
    resend("reextract", { hash: result.hash, sighting: result.sighting }, reextract, "Queued for OCR"),
  );
  return card;
}

// Indexing status: live Job counts, pause and resume, concurrency, and
// failed Jobs with a Retry button.

let paused = false;

function renderStatus({ jobs, paused: isPaused, recent_errors: errors }) {
  paused = isPaused;
  jobCounts.textContent =
    `${jobs.queued} queued · ${jobs.extracting} extracting · ${jobs.indexed} indexed · ${jobs.failed} failed` +
    (paused ? " · paused" : "");
  pauseButton.textContent = paused ? "Resume indexing" : "Pause indexing";
  failedJobs.hidden = errors.length === 0;
  errorList.replaceChildren(
    ...errors.map((job) => {
      const item = errorTemplate.content.firstElementChild.cloneNode(true);
      item.querySelector(".filename").textContent = job.filename || job.hash.slice(0, 12);
      item.querySelector(".error").textContent = job.error;
      const retry = item.querySelector(".retry");
      if (job.sighting) {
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
  } catch (e) {
    jobCounts.textContent = `Cannot reach the DocHound daemon: ${e.message}`;
  }
}

async function updateJobSettings(change) {
  try {
    await browser.runtime.sendMessage({ type: "update_jobs_settings", ...change });
    await refreshStatus();
  } catch (e) {
    jobCounts.textContent = `Cannot change indexing settings: ${e.message}`;
  }
}

pauseButton.addEventListener("click", () => updateJobSettings({ paused: !paused }));
concurrencyInput.addEventListener("change", () => {
  const n = Number(concurrencyInput.value);
  if (Number.isInteger(n) && n >= 1) updateJobSettings({ concurrency: n });
});

// The background page sends Status while Jobs are running.
browser.runtime.onMessage.addListener((message) => {
  if (message?.type === "status") renderStatus(message.status);
});

refreshStatus();

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  const query = queryInput.value.trim();
  if (!query) return;
  status.textContent = "Searching…";
  list.replaceChildren();
  try {
    const reply = await browser.runtime.sendMessage({ type: "text_search", query });
    list.replaceChildren(...reply.results.map(renderResult));
    const more = reply.has_more ? " (showing the first page)" : "";
    status.textContent = reply.results.length
      ? `${reply.results.length} result${reply.results.length === 1 ? "" : "s"}${more}`
      : "No attachments match.";
  } catch (e) {
    status.textContent = `Search failed: ${e.message}`;
  }
});

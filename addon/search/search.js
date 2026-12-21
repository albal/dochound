// The DocHound search tab: runs Text Search and opens the matching message.

const MATCH_START = "\u0002";
const MATCH_END = "\u0003";

const form = document.getElementById("search-form");
const queryInput = document.getElementById("query");
const status = document.getElementById("status");
const list = document.getElementById("results");
const cardTemplate = document.getElementById("result-card");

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

function renderResult(result) {
  const card = cardTemplate.content.firstElementChild.cloneNode(true);
  card.querySelector(".filename").textContent = result.filename;
  card.querySelector(".method").textContent = describeMethod(result);
  renderSnippet(card.querySelector(".snippet"), result.snippet.replaceAll("\f", ""));
  card.querySelector(".message").textContent = describeMessage(result.sighting);
  const open = card.querySelector(".open");
  open.addEventListener("click", () => openMessage(result, open));
  return card;
}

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

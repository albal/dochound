// Visual Search on the search page: the request each search mode sends,
// what the page says about Visual Search, and the Immich settings it saves.
// Kept free of DOM and `browser` so it can be tested on its own.

/**
 * The message the search page sends the background page for one page of
 * results. `mode` is "text" (Text Search) or "visual" (Visual Search); the
 * two are separate searches with their own rankings.
 */
export function searchMessage(mode, query, filters, offset, limit) {
  if (mode === "visual") return { type: "visual_search", description: query, filters, offset, limit };
  return { type: "text_search", query, filters, offset, limit };
}

/**
 * What to say about Visual Search, from Status's `visual`, and whether the
 * Visual mode can be used.
 */
export function visualStatusText(visual) {
  switch (visual?.state) {
    case "available":
      return {
        usable: true,
        text: `Visual Search ready: ${visual.embedded} of ${visual.images} images embedded with ${visual.model}`,
      };
    case "unavailable":
      return { usable: false, text: `Visual Search unavailable: ${visual.error ?? "Immich ML is not answering"}` };
    default:
      return { usable: false, text: "Visual Search is off. Switch it on in the Immich settings below." };
  }
}

/** The `immich` settings update from the settings form's values. */
export function immichUpdate({ enabled, endpoint, model }) {
  return { enabled: Boolean(enabled), endpoint: endpoint.trim(), model: model.trim() };
}

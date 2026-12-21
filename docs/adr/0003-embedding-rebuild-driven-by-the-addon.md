# The add-on drives the rebuild of image embeddings after a model change

The spec says that when the daemon sees a model name different from the one on stored embeddings, it rebuilds every image embedding in the background. But the daemon has no image bytes to rebuild from: ADR-0002 deletes a Blob's staging file as soon as its Job ends, and nothing else keeps plaintext. So the add-on drives the rebuild, the same way it drives retries. The daemon only says what needs doing: **Embeddings to Rebuild** pages through the image Blobs that have no embedding from the current model, each with a Sighting that still has a Location. The add-on fetches each Attachment through that Sighting, checks its hash, and uploads it with `embed_only`. An embed-only upload runs no text extraction and no OCR, and is queued behind every ordinary Job, so a rebuild never redoes OCR or holds up new indexing. The add-on sends a few at a time and waits for them to be embedded before sending more, while Thunderbird is open and Visual Search is switched on and available. It stops when Immich becomes unavailable or the queue is paused, and tries again later. The daemon's list is the only state, so it carries on after a restart with whatever is left. Status shows "rebuilding N/M" while anything is left. The same mechanism fills in images indexed while Visual Search was off, or while Immich was down.

## Considered Options

- **Keep image bytes in the daemon so it can rebuild on its own**: rejected for the reasons in ADR-0002. It would keep a plaintext copy of every image Attachment on disk.
- **Reuse an upload with `force_ocr`**: rejected. That re-extracts the text too, so a model change would redo OCR on every image.
- **Make the rebuild an ordinary Job**: rejected. Job counts and states describe text extraction; an embedding failure must not fail an indexed Blob, and the rebuild must wait behind new indexing.

## Consequences

- A rebuild only makes progress while Thunderbird is open. Once Thunderbird closes, the daemon embeds what it has already been sent and then exits as usual.
- An image whose only Sightings belong to another Thunderbird profile, or whose message has gone without its Location being removed, can't be fetched. It stays on the list, and "rebuilding N/M" stays shown, until another profile fetches it or clean-up removes it.
- An image that Immich can't embed although it is up is not asked for again with that model. A later model change tries it again.

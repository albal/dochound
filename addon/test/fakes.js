// Fakes for the add-on indexing core: Thunderbird's messages and accounts
// APIs, and a native port backed by a pretend daemon.

/**
 * A fake `messenger.messages`. `store` maps a message id to
 * `{ attachments: [{ partName, name, contentType, bytes }] }`.
 */
export function fakeMessagesApi(store) {
  return {
    async listAttachments(id) {
      return store[id].attachments.map(({ bytes, ...a }) => ({ ...a, size: bytes.length }));
    },
    async getAttachmentFile(id, partName) {
      const a = store[id].attachments.find((x) => x.partName === partName);
      if (!a) throw new Error(`no part ${partName} in message ${id}`);
      return new File([a.bytes], a.name, { type: a.contentType });
    },
  };
}

/** A fake `messenger.accounts`. `accounts` is a list of MailAccount objects. */
export function fakeAccountsApi(accounts) {
  return {
    async get(id) {
      return accounts.find((a) => a.id === id) ?? null;
    },
  };
}

/**
 * A fake native port that answers like the shim and daemon would and records
 * every message the add-on sends. Pass `overrides` to change a reply:
 * `overrides[op](message)` returns a reply body or undefined for the default.
 */
export function fakeNativePort(overrides = {}) {
  const sent = [];
  const messageListeners = [];
  const disconnectListeners = [];
  const uploads = new Map();
  const port = {
    sent,
    /** Reassembled bytes of each completed upload, by hash. */
    uploads,
    postMessage(message) {
      // Native messaging carries JSON; anything else would be lost.
      const wire = JSON.parse(JSON.stringify(message));
      sent.push(wire);
      queueMicrotask(() => {
        const body = overrides[wire.op]?.(wire) ?? defaultReply(wire, uploads);
        for (const l of messageListeners) l({ id: wire.id, ...body });
      });
    },
    onMessage: { addListener: (l) => messageListeners.push(l) },
    onDisconnect: { addListener: (l) => disconnectListeners.push(l) },
    disconnect() {
      for (const l of disconnectListeners) l(port);
    },
    /** Simulates the host going away. */
    crash(error) {
      port.error = { message: error };
      for (const l of disconnectListeners) l(port);
    },
  };
  return port;
}

function defaultReply(message, uploads) {
  switch (message.op) {
    case "record_sighting":
      return { result: "sighting_recorded", created: true };
    case "upload_blob": {
      const parts = uploads.get(message.hash + ":pending") ?? [];
      parts.push(Buffer.from(message.data, "base64"));
      if (!message.done) {
        uploads.set(message.hash + ":pending", parts);
        return { result: "chunk_stored" };
      }
      uploads.delete(message.hash + ":pending");
      uploads.set(message.hash, new Uint8Array(Buffer.concat(parts)));
      return { result: "blob_uploaded", job: "indexed", error: null };
    }
    case "text_search":
      return { result: "search_results", results: [], has_more: false };
    default:
      return { result: "error", code: "bad_request", message: `unknown op ${message.op}` };
  }
}

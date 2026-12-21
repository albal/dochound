// Indexing new mail as it arrives, for each Account that opted in (its
// `new_mail` opt-in in the daemon's Settings; off by default). New mail goes
// through the indexing core exactly as a manual run does, so Check Blob and
// the skip rules apply unchanged.
//
// It depends only on injected interfaces, so tests can fake them:
// - `messages`: `continueList(listId)`, and `abortList(listId)` if present
// - `accounts`: `get(accountId)`
// - `daemon`: `request(body)` from ./daemon-client.js
// - `indexer`: from ./indexer.js
// - `run(action)`: runs one indexing action, such as background.js's queue
//   that serialises indexing and reports it on the badge; by default it just
//   calls `action()`

import { accountKey } from "./indexer.js";

export function createNewMailWatcher({ messages, accounts, daemon, indexer, run = (action) => action() }) {
  const keys = new Map();

  async function keyFor(accountId) {
    if (!keys.has(accountId)) {
      const account = await accounts.get(accountId);
      keys.set(accountId, account ? accountKey(account) : null);
    }
    return keys.get(accountId);
  }

  async function handle(folder, list, settings) {
    const key = await keyFor(folder.accountId);
    if (!key || !settings.accounts?.[key]?.new_mail) {
      if (list.id) await messages.abortList?.(list.id);
      return;
    }
    await run(() => indexer.indexList(list, { settings }));
  }

  // The burst being handled: events that arrive while it runs join it and
  // share its settings, so a burst of new mail reads them once.
  let burst = null;

  async function drain(current) {
    try {
      const { result, ...settings } = await daemon.request({ op: "get_settings" });
      while (current.events.length) {
        const { folder, list } = current.events.shift();
        await handle(folder, list, settings);
      }
    } finally {
      // Nothing is awaited between the last check and here, so no event is lost.
      if (burst === current) burst = null;
    }
  }

  return {
    /**
     * The `messages.onNewMailReceived` listener: indexes the new messages in
     * `folder` if its Account opted in to new mail, and otherwise leaves
     * them alone. Events that arrive while earlier ones are being handled
     * join them and share one read of the settings. Resolves once the
     * burst it joined is handled.
     */
    onNewMail(folder, list) {
      if (!burst) {
        const current = { events: [] };
        burst = current;
        current.done = Promise.resolve().then(() => drain(current));
      }
      burst.events.push({ folder, list });
      return burst.done;
    },
  };
}

/** The Settings update that opts one Account in to (or out of) indexing new mail. */
export function newMailUpdate(accountKey, on) {
  return { accounts: { [accountKey]: { new_mail: on } } };
}

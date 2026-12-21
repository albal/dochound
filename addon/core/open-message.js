// Open Message: finds the message behind a search result's Sighting in this
// Thunderbird profile and opens it.
//
// It tries each of the Sighting's Locations in turn. A Location whose folder
// is gone, or whose folder no longer holds the message, is removed from the
// Index. When no Location holds the message, it searches the whole Account.
// A message with its own Message-ID is looked up by it; one with a Synthetic
// Message-ID by a header search on From and Date, keeping only the message
// whose Synthetic Message-ID matches.
//
// It depends only on injected interfaces, so tests can fake them:
// - `accounts`: `list()`
// - `folders`: `query({accountId, path})`
// - `messages`: `query(queryInfo)`, `continueList(listId)`
// - `messageDisplay`: `open({messageId, location, active})`
// - `daemon`: `request(body)` from ./daemon-client.js

import { accountKey, allMessages } from "./indexer.js";
import { syntheticMessageId } from "./message-id.js";

/** Slack either side of the Sighting's date; Thunderbird compares whole seconds. */
const DATE_SLACK_MS = 1000;

export function createMessageOpener({ accounts, folders, messages, messageDisplay, daemon }) {
  /**
   * The Thunderbird accounts in this profile with the Sighting's Account key.
   * Matched by key, not `id_hint`: account ids differ between profiles.
   */
  async function accountsFor(account) {
    return (await accounts.list()).filter((a) => accountKey(a) === account.key);
  }

  /** The folders with exactly this path in the given accounts. */
  async function foldersAt(accountIds, path) {
    const found = [];
    for (const accountId of accountIds) {
      // A string path is matched loosely, so keep only the exact path.
      found.push(...(await folders.query({ accountId, path })).filter((f) => f.path === path));
    }
    return found;
  }

  /** The first message within `scope` (a folderId or accountId) that is the Sighting's message. */
  async function find(sighting, scope) {
    if (!sighting.synthetic) {
      const list = await messages.query({ ...scope, headerMessageId: sighting.message_id });
      for await (const header of allMessages(messages, list)) return header;
      return null;
    }
    const query = {
      ...scope,
      fromDate: new Date(sighting.date - DATE_SLACK_MS),
      toDate: new Date(sighting.date + DATE_SLACK_MS),
    };
    if (sighting.author) query.author = sighting.author;
    for await (const header of allMessages(messages, await messages.query(query))) {
      if ((await syntheticMessageId(header)) === sighting.message_id) return header;
    }
    return null;
  }

  /** Searches each Location in turn; returns the message found and the Locations that don't hold it. */
  async function searchLocations(sighting, accountIds) {
    const gone = [];
    for (const path of sighting.folders) {
      let found = null;
      try {
        for (const folder of await foldersAt(accountIds, path)) {
          found = await find(sighting, { folderId: folder.id });
          if (found) break;
        }
      } catch (e) {
        // Thunderbird couldn't search the folder, so we can't tell; keep it.
        console.warn(`DocHound: cannot search ${path}:`, e);
        continue;
      }
      if (found) return { found, gone };
      gone.push(path);
    }
    return { found: null, gone };
  }

  async function removeLocations(sighting, paths) {
    const removed = [];
    for (const folder of paths) {
      try {
        await daemon.request({
          op: "remove_location",
          account: sighting.account,
          message_id: sighting.message_id,
          folder,
        });
        removed.push(folder);
      } catch (e) {
        console.warn(`DocHound: cannot remove Location ${folder}:`, e);
      }
    }
    return removed;
  }

  return {
    /**
     * Finds the message of a Sighting in this profile the way `open` does,
     * without opening it or removing Locations. Used to fetch a Blob's
     * Attachment again for a retry or forced re-extraction.
     * @returns {Promise<object|null>} the MessageHeader, or null if not found
     */
    async locate(sighting) {
      const accountIds = (await accountsFor(sighting.account)).map((a) => a.id);
      if (!accountIds.length) return null;
      const { found } = await searchLocations(sighting, accountIds);
      return found ?? (await find(sighting, { accountId: accountIds }));
    },

    /**
     * Opens the message of a Sighting (a search result's `sighting`) in a tab.
     * @returns {Promise<{opened: boolean, folder: string|null, removed: string[]}>}
     *   `folder` is the path the message was opened from; `removed` lists the
     *   Locations removed because they no longer hold the message.
     */
    async open(sighting) {
      const accountIds = (await accountsFor(sighting.account)).map((a) => a.id);
      // An Account from another profile: we can't tell whether the message is gone.
      if (!accountIds.length) return { opened: false, folder: null, removed: [] };

      let { found, gone } = await searchLocations(sighting, accountIds);
      if (!found) found = await find(sighting, { accountId: accountIds });
      if (found) await messageDisplay.open({ messageId: found.id, location: "tab", active: true });
      const removed = await removeLocations(sighting, gone);
      return { opened: Boolean(found), folder: found?.folder?.path ?? null, removed };
    },
  };
}

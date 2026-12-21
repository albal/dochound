// The search page's request building: filters from the form, and the
// folders offered for the folder filter.

import { test } from "node:test";
import assert from "node:assert/strict";

import { buildFilters, folderPaths, othersLabel } from "../core/search-request.js";

const EMPTY_FORM = { sender: "", dateFrom: "", dateTo: "", fileType: "", account: "", folder: "" };

test("an empty form sets no filters", () => {
  assert.deepEqual(buildFilters(EMPTY_FORM), {});
});

test("the sender, account and folder are passed on trimmed", () => {
  const filters = buildFilters({
    ...EMPTY_FORM,
    sender: "  bank.example ",
    account: "al@example.com/imap",
    folder: " /INBOX/Receipts ",
  });
  assert.deepEqual(filters, {
    sender: "bank.example",
    account: "al@example.com/imap",
    folder: "/INBOX/Receipts",
  });
});

test("the date range covers whole local days, the last one included", () => {
  const filters = buildFilters({ ...EMPTY_FORM, dateFrom: "2025-01-31", dateTo: "2025-02-28" });
  assert.equal(filters.date_from, new Date(2025, 0, 31).getTime());
  assert.equal(filters.date_to, new Date(2025, 2, 1).getTime(), "midnight after 28 February");
});

test("a file type choice becomes its filename extensions", () => {
  assert.deepEqual(buildFilters({ ...EMPTY_FORM, fileType: "pdf" }).file_types, ["pdf"]);
  assert.deepEqual(
    buildFilters({ ...EMPTY_FORM, fileType: "images" }).file_types,
    ["png", "jpg", "jpeg", "webp", "tif", "tiff"],
  );
});

test("folder paths are listed depth first from an account's folder tree", () => {
  const account = {
    rootFolder: {
      path: "/",
      subFolders: [
        { path: "/INBOX", subFolders: [{ path: "/INBOX/Receipts", subFolders: [] }] },
        { path: "/[Gmail]", subFolders: [{ path: "/[Gmail]/All Mail" }] },
      ],
    },
  };
  assert.deepEqual(folderPaths(account), ["/INBOX", "/INBOX/Receipts", "/[Gmail]", "/[Gmail]/All Mail"]);
  assert.deepEqual(folderPaths({ folders: [{ path: "/Inbox" }] }), ["/Inbox"], "older API shape");
  assert.deepEqual(folderPaths({}), []);
});

test("the others label counts messages", () => {
  assert.equal(othersLabel(1), "Also in 1 other message");
  assert.equal(othersLabel(4), "Also in 4 other messages");
});

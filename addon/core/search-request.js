// Building Text Search requests from the search page's form. Kept free of
// DOM and `browser` so it can be tested on its own.

/** Filename extensions behind each file type choice on the form. */
export const FILE_TYPES = {
  pdf: ["pdf"],
  images: ["png", "jpg", "jpeg", "webp", "tif", "tiff"],
};

/** Local midnight at the start of a `YYYY-MM-DD` day, plus `days`, in ms. */
function startOfDay(value, days = 0) {
  const [y, m, d] = value.split("-").map(Number);
  return new Date(y, m - 1, d + days).getTime();
}

/**
 * The protocol's `filters` from the form's values (all strings). Empty
 * fields set no filter. The date range covers whole local days and
 * includes the last one.
 */
export function buildFilters({ sender, dateFrom, dateTo, fileType, account, folder }) {
  const filters = {};
  if (sender?.trim()) filters.sender = sender.trim();
  if (dateFrom) filters.date_from = startOfDay(dateFrom);
  if (dateTo) filters.date_to = startOfDay(dateTo, 1);
  if (FILE_TYPES[fileType]) filters.file_types = FILE_TYPES[fileType];
  if (account) filters.account = account;
  if (folder?.trim()) filters.folder = folder.trim();
  return filters;
}

/**
 * Every folder path in an account from `accounts.list(true)`, depth first.
 * Paths match the Location folders the indexer records.
 */
export function folderPaths(account) {
  const paths = [];
  const walk = (folders) => {
    for (const f of folders ?? []) {
      paths.push(f.path);
      walk(f.subFolders);
    }
  };
  walk(account.rootFolder?.subFolders ?? account.folders);
  return paths;
}

/** The text of a card's expander for `n` other matching Sightings. */
export function othersLabel(n) {
  return `Also in ${n} other message${n === 1 ? "" : "s"}`;
}

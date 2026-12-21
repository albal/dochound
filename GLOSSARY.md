# DocHound

DocHound makes the contents of email attachments searchable from inside Thunderbird, entirely on the user's machine.

## Language

**Attachment**:
A file part of an email message as Thunderbird presents it. Exists only in the mail client, never as a stored record in DocHound.
_Avoid_: Document, file (when meaning a stored record)

**Blob**:
The unique bytes of an attachment, identified solely by their SHA-256 hash. The same bytes seen in any number of messages or accounts are one Blob, and their text is extracted once.
_Avoid_: Document, file, record

**Sighting**:
One occurrence of a Blob as a named part of one message in one Account, identified by Account, Message-ID and part name. A Blob has one or more Sightings; a forwarded PDF is one Blob with several Sightings. A Sighting with no Locations left ceases to exist.
_Avoid_: Message link, message ref, attachment seen, message coordinates

**Location**:
A folder in which a Sighting's message has been seen. One Sighting can have several Locations, as with Gmail labels.
_Avoid_: Folder link, path

**Synthetic Message-ID**:
A Message-ID that DocHound derives from a message's headers and size when the message has none of its own. It is always marked as synthetic.

**Account**:
A mail account as DocHound knows it, identified by its **Account key**: its email address and account type (such as IMAP or POP), so it stays the same across Thunderbird profile rebuilds and account re-adds.
_Avoid_: Account UUID, account id (Thunderbird's own, which is not stable)

**Encrypted Sighting**:
A Sighting from an S/MIME or PGP encrypted message. Not indexed unless the user opts in for that Account.

**Skipped Sighting**:
A Sighting whose bytes were deliberately not sent for extraction, recorded with its reason (encrypted, too large, excluded file type).

**Job**:
The text-extraction work for one Blob. A Job is queued, extracting, indexed or failed; skipping is never a Job state.
_Avoid_: Task, OCR job (when the Blob needs no OCR)

**Index**:
The single store of Blobs, Sightings and their text for one OS user, shared by all of that user's Thunderbird profiles.
_Avoid_: Database, library

**Re-index**:
Going over a folder or a set of messages again to add new Sightings, remove Locations that are gone, and reconsider Skipped Sightings against the current settings.

**Text Search**:
Finding Blobs by words in their extracted text or filename.

**Visual Search**:
Finding image Blobs by a plain-language description of what they show, using image embeddings. It is a separate mode from Text Search, with its own ranking.
_Avoid_: Semantic search, hybrid search

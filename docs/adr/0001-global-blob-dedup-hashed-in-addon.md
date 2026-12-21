# Blobs are deduplicated globally by SHA-256, and the add-on hashes before sending

The original PRD keyed extracted text by `(account, sha256)` and had the daemon hash attachments after receiving them. We chose instead to key a Blob by SHA-256 alone across all Accounts, with the Account recorded only on each Sighting, and to have the add-on hash an attachment with `crypto.subtle` and ask the daemon whether the Blob is known before sending any bytes. All data stays in one local database for one user, so keeping separate copies for each Account protected nothing and repeated the OCR work. Hashing first means re-indexing a large folder such as Gmail All Mail sends only new Sightings, not the bytes again. The daemon still checks the hash of any bytes it receives.

## Considered Options

- **Separate text for each Account `(account, sha256)`**: rejected. It doubles the OCR work for mail shared across accounts, and it offers no isolation because everything sits in one database.
- **Daemon-side hashing only**: rejected. Every duplicate would still cross Native Messaging in chunks.

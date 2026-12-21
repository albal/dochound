# Retries and forced re-extraction re-send the bytes from the add-on

The daemon keeps a Blob's bytes only while its Job is queued or extracting, and deletes the staging file as soon as the Job ends, whether it was indexed or failed. To retry a failed Job, or to re-extract a Blob with forced OCR, the add-on fetches the Attachment again through one of the Blob's Sightings (Account, Message-ID and part name, which Status and Text Search results carry), checks its hash and uploads it again. Uploading a failed Blob retries its Job; uploading with `force_ocr` re-extracts the Blob and replaces its text once the new Job succeeds. So the spec's "Retry Job / Re-extract Blob" operation is Upload Blob with a flag, not a separate request.

## Considered Options

- **Keep the staging file until the Job is indexed**: rejected. A failed Job would leave a plaintext copy of an Attachment on disk for as long as it stays failed, against the rule that no plaintext copies pile up. It would also not help forced re-extraction, which runs on Blobs whose bytes are already gone.
- **Keep every Blob's bytes in the Index**: rejected for the same reason, and it would double the disk used by mail.

## Consequences

A retry or re-extraction needs the message to still be in Thunderbird. A failed Blob whose Sightings have no Locations left cannot be retried, which is fine because it would be removed by clean-up anyway.

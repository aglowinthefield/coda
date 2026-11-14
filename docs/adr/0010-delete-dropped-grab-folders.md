# ADR 0010: coda deletes the download folder of a grab it gave up on

## Context

A failed, stalled or cancelled grab leaves its files in slskd's downloads
directory (`coda/<id>-<hex> <name>`). Nothing reads them again: a retry gets a
new destination, and only `downloaded` grabs are handed to the importer. On
2026-11-14, 48 such folders held 9.2 GiB; 35 were albums already handed off
from another source.

## Decision

1. When every transfer of a dropped grab's batch has finished, the monitor
   asks slskd to delete the grab's destination folder
   (`DELETE /api/v0/files/downloads/directories/{base64}`), then removes the
   transfers from the downloads list. This is the first file deletion coda
   causes; it goes through `SlskdWriter`, so the kill switch stops it.
2. slskd does the deleting, not coda. The downloads directory is slskd's, and
   the call is confined to it by slskd. coda only sends a path that is exactly
   `coda/<grab segment>`.
3. A failed call leaves the transfers listed, so the next tick retries. A 403
   (slskd's `remote_file_management` off) is logged and the transfers are
   removed anyway; the folders stay.
4. Folders that existed before this change are not touched.

## Consequences

- slskd must run with `remote_file_management: true`, which also exposes file
  deletion to anyone holding its API key.
- The route cannot carry a base64 `/`. `files::directory_param` shifts the
  bytes with a `./` prefix, which slskd resolves to the same folder.

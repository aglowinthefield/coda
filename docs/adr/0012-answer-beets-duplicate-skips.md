# ADR 0012: a person can tell the importer what to do about a same-named album

## Context

beets' duplicate check compares names (`duplicate_keys: albumartist album`),
not MusicBrainz ids, and its `duplicate_action: skip` exits 0. So a download
of the right release, matched at 100%, is skipped when the library already
holds an album of the same artist and title: an untagged rip, or a copy
tagged as a sibling release group (a single that shares its album's title).
coda's ownership check is by id, so it saw beets holding nothing and the
files still in the folder, and showed the row as Refused with no reason.
On 2026-12-17, 23 of 260 refused rows were this.

## Decision

1. The Imports page names these rows Duplicate. At request time it looks up
   the group's artist and title in MusicBrainz and the albums of the same
   titles in beets (folded with `norm_key`), and shows the library copy:
   names, tagged release or untagged, track count, formats, path. Nothing is
   stored; a duplicate stops being one as soon as beets changes.
2. A person can retry the import with `keep` (import beside it) or `remove`
   (replace it). The answer is stored on the hand-off as `duplicate_action`
   and applies to that one import; the next retry clears it.
3. coda still never writes the library. It passes the answer to the importer
   (`CODA_DUPLICATE_ACTION` for `command`, the `duplicate_action` field for
   `webhook`), and beets does the removing. betanin and wrtag ignore it.

## Consequences

- `remove` deletes the old album's files, through beets, with no undo. The
  page shows the copy and asks for confirmation before sending it.
- The name lookup scans beets' albums by title on each Imports page load:
  9 ms for 261 titles against 22,542 albums. beets has no index on `album`
  and coda may not add one, so this grows with the library.

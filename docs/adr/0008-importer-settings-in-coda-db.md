# ADR 0008: Importer settings can be saved in coda.db, key included

## Context

ADR 0007 made the importer a choice, read from `CODA_IMPORTER*` at start-up.
Changing it meant editing `.env` and restarting coda, and a user who installs
coda for its UI expects to pick an importer from that UI.

Saving the settings from a page puts the importer's API key in `coda.db`,
and so in every nightly `VACUUM INTO` snapshot (ADR 0003). The header of
`crates/coda-server/src/main.rs` names the failure to avoid: Huntarr leaked
every connected service's key through one unauthenticated endpoint.

coda is often run with `--no-auth` on a trusted network. The `command`
importer runs a program of the user's choosing on every finished folder, so
a page that can set it lets anyone who can reach coda run anything as coda.

## Decision

1. A value saved from the settings page overrides its `CODA_IMPORTER*`
   variable field by field: `importer.kind`, `importer.url`,
   `importer.api_key`, `importer.path_map` and `importer.operation` in the
   `setting` table. An absent row means "use `.env`"; an empty string saves a
   blank over it. `.env`-only setups keep working unchanged.
2. The key is write-only. `GET /api/settings/importer` reports whether a key
   is set and where it came from, never the key. The page can replace it or
   drop the saved one, falling back to `.env`. A stored key is only sent
   where it was set for: changing the importer kind or URL, whether to save
   or to Test, needs the key typed again.  `.env`'s own kind, URL and key
   together are exempt.
3. `command` stays `.env`-only. The page shows it and can switch away from
   it, but `PUT /api/settings/importer` refuses `kind: "command"`, and the
   program path is never read from `coda.db`.
4. A save takes effect at once. Settings are built into an importer before
   anything is written; a set that would not build is refused with the
   reason (422). The monitor reads the live importer through `ImporterSlot`
   on each pass, so no restart is needed.
5. A bad `.env` still stops start-up. A saved value that no longer builds
   (say `.env` changed under it) turns hand-off off and shows the reason on
   the page, because the page that fixes it is served by the same process.

slskd, the MusicBrainz replica and beets stay in `.env`: coda needs them to
start, and they change about as often as the host does.

## Consequences

- `coda.db` and its backups now hold a credential when one is saved. Treat
  the backup directory like `.env`. A user who wants no secrets in `coda.db`
  keeps the key in `.env` and never types it into the page.
- Anyone who can reach the API can point hand-off at a different URL, which
  would send that host the folder paths and album names, but not the stored
  key. With auth on, that is a signed-in user; with `--no-auth` it is the
  network.
- `GET /api/health` reports the importer by the same read-only check as the
  page's Test button, cached for 30 s, and slskd by a real request,
  replacing the `not_configured` placeholders. Health is public, so these
  two report up or down without error text; the Test button has the detail.

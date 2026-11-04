#!/usr/bin/env bash
# Import a curated MusicBrainz subset into Postgres.
#
# Idempotent and resumable: each stage writes a marker into $STATE_DIR and is
# skipped on re-run. Safe to Ctrl-C and re-invoke.
#
#   ./import-mb.sh                 # latest dump, auto schema name
#   ./import-mb.sh --release 20260912-002318
#   ./import-mb.sh --force-stage copy   # redo one stage and everything after
#   ./import-mb.sh --switch            # import then flip search_path atomically
#   ./import-mb.sh --switch --drop-old # ...and drop the previous schema
#
# Loads ONLY the 39 tables coda queries. See docs/adr/0001-yoink.md and the
# plan for why the full 350GB musicbrainz-docker stack is not used.
set -euo pipefail

BASE_URL=${BASE_URL:-https://data.metabrainz.org/pub/musicbrainz/data/fullexport}
DATA_DIR=${DATA_DIR:-/kura/coda/mb}
PGHOST=${PGHOST:-localhost}
PGPORT=${PGPORT:-5433}
PGUSER=${PGUSER:-coda}
PGDATABASE=${PGDATABASE:-coda_mb}
# There is no postgres client on this host, only inside the container, so psql
# is dispatched through `docker exec` unless a host psql turns up.
CODA_PG_CONTAINER=${CODA_PG_CONTAINER:-coda-mb}
# musicbrainz-server ref supplying the DDL. Validated against the dump's own
# SCHEMA_SEQUENCE and column counts before use -- see stage `ddl`.
MB_SERVER_REF=${MB_SERVER_REF:-master}

RELEASE=""
FORCE_STAGE=""
SWITCH=0
DROP_OLD=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --release)     RELEASE="$2"; shift 2 ;;
    --force-stage) FORCE_STAGE="$2"; shift 2 ;;
    --switch)      SWITCH=1; shift ;;
    --drop-old)    DROP_OLD=1; shift ;;
    -h|--help)     sed -n '2,14p' "$0"; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

# ---------------------------------------------------------------- table list
# 39 tables, all in @CORE_TABLE_LIST (CC0). Deliberately excludes edit history,
# annotations, tags and cover art.
ENTITY_TABLES=(
  artist artist_credit artist_credit_name artist_alias artist_alias_type
  artist_type label label_type release release_group release_label
  release_country release_unknown_country release_status release_packaging
  release_group_primary_type release_group_secondary_type
  release_group_secondary_type_join medium medium_format track recording
)
# Series membership lives in link tables. Omitting these silently kills series
# support -- the single easiest mistake to make here.
SERIES_TABLES=(
  series series_type series_ordering_type
  l_release_series l_release_group_series l_label_series l_artist_series
  link link_type link_attribute_text_value link_text_attribute_type
)
LOOKUP_TABLES=( area country_area iso_3166_1 script language gender )
TABLES=( "${ENTITY_TABLES[@]}" "${SERIES_TABLES[@]}" "${LOOKUP_TABLES[@]}" )

log()  { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m warn\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31merror\033[0m %s\n' "$*" >&2; exit 1; }

if command -v psql >/dev/null 2>&1; then
  PSQL_MODE=host
else
  PSQL_MODE=docker
  docker inspect -f '{{.State.Running}}' "$CODA_PG_CONTAINER" 2>/dev/null | grep -qx true \
    || die "no host psql and container '$CODA_PG_CONTAINER' is not running -- \`docker compose up -d coda-mb\`"
fi

# SQL always arrives on stdin, never via -f: in docker mode the file would have
# to exist inside the container, and stdin sidesteps that entirely.
psql_() {
  if [[ $PSQL_MODE == host ]]; then
    PGPASSWORD="${PGPASSWORD:-}" psql -v ON_ERROR_STOP=1 -h "$PGHOST" -p "$PGPORT" \
      -U "$PGUSER" -d "$PGDATABASE" "$@"
  else
    docker exec -i -e PGPASSWORD="${PGPASSWORD:-}" "$CODA_PG_CONTAINER" \
      psql -v ON_ERROR_STOP=1 -U "$PGUSER" -d "$PGDATABASE" "$@"
  fi
}

# Same, but tolerates errors -- for DDL that may already exist.
psql_soft() {
  if [[ $PSQL_MODE == host ]]; then
    PGPASSWORD="${PGPASSWORD:-}" psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$PGDATABASE" "$@"
  else
    docker exec -i -e PGPASSWORD="${PGPASSWORD:-}" "$CODA_PG_CONTAINER" \
      psql -U "$PGUSER" -d "$PGDATABASE" "$@"
  fi
}

# Host path -> the path the Postgres server sees. docker-compose.yml mounts
# $DATA_DIR at /dumps, and COPY below is server-side, so it resolves there.
cpath() { printf '%s' "/dumps${1#"$DATA_DIR"}"; }

# Stage markers. `--force-stage X` clears X and every later stage.
STAGES=(fetch extract ddl copy index search finalize derive)
stage_done() { [[ -f "$STATE_DIR/$1.done" ]]; }
mark_done()  { touch "$STATE_DIR/$1.done"; }
clear_from() {
  local seen=0
  for s in "${STAGES[@]}"; do
    [[ "$s" == "$1" ]] && seen=1
    (( seen )) && rm -f "$STATE_DIR/$s.done"
  done
}

# ------------------------------------------------------------------- resolve
if [[ -z "$RELEASE" ]]; then
  log "resolving LATEST"
  RELEASE=$(curl -fsS -m 30 "$BASE_URL/LATEST" | tr -d '\r\n')
  [[ -n "$RELEASE" ]] || die "could not resolve LATEST"
fi
DUMP_URL="$BASE_URL/$RELEASE"
DUMP_DIR="$DATA_DIR/dumps/$RELEASE"
STATE_DIR="$DATA_DIR/state/$RELEASE"
SCHEMA="mb_${RELEASE%%-*}"          # e.g. mb_20260912
mkdir -p "$DUMP_DIR" "$STATE_DIR"
[[ -n "$FORCE_STAGE" ]] && clear_from "$FORCE_STAGE"

log "release $RELEASE -> schema $SCHEMA on $PGHOST:$PGPORT/$PGDATABASE"

# --------------------------------------------------------------- 1. fetch
if stage_done fetch; then log "fetch: already done"; else
  curl -fsS -m 60 -o "$DUMP_DIR/MD5SUMS" "$DUMP_URL/MD5SUMS"
  # MD5SUMS lines are "<md5> *mbdump.tar.bz2" -- a binary-mode marker, not a
  # plain space. md5sum -c accepts the '*'; the grep must expect it.
  verify_md5() { ( cd "$DUMP_DIR" && grep -- ' \*mbdump\.tar\.bz2$' MD5SUMS | md5sum -c --status - ); }

  # Check before downloading. `curl -C -` on an ALREADY-COMPLETE file asks for a
  # range starting at EOF, the server answers 416, and -f makes curl exit
  # non-zero -- which under `set -e` would kill the script on every re-run after
  # a success. The stage marker normally prevents reaching here, but not when
  # the dump was fetched out-of-band.
  if [[ -f "$DUMP_DIR/mbdump.tar.bz2" ]] && verify_md5; then
    log "mbdump.tar.bz2 already present and md5-verified, skipping download"
  else
    log "fetching mbdump.tar.bz2 (~7.5GB, resumable)"
    curl -fL --retry 5 --retry-delay 5 -C - -o "$DUMP_DIR/mbdump.tar.bz2" "$DUMP_URL/mbdump.tar.bz2"
    log "verifying md5"
    verify_md5 || die "md5 mismatch -- delete $DUMP_DIR/mbdump.tar.bz2 and retry"
  fi
  mark_done fetch
fi

# --------------------------------------------------------------- 2. extract
# Only our 39 tables plus the two metadata files. Extracting the whole tarball
# would cost ~100GB of tables we never query.
if stage_done extract; then log "extract: already done"; else
  log "extracting ${#TABLES[@]} tables + metadata"
  # SCHEMA_SEQUENCE and TIMESTAMP sit at the ARCHIVE ROOT, alongside COPYING,
  # README and REPLICATION_SEQUENCE -- not inside mbdump/ with the table files.
  members=(SCHEMA_SEQUENCE TIMESTAMP)
  for t in "${TABLES[@]}"; do members+=("mbdump/$t"); done
  tar -xjf "$DUMP_DIR/mbdump.tar.bz2" -C "$DUMP_DIR" "${members[@]}"
  mark_done extract
fi

SCHEMA_SEQUENCE=$(tr -d ' \r\n' < "$DUMP_DIR/SCHEMA_SEQUENCE")
log "dump schema sequence: $SCHEMA_SEQUENCE"

for t in "${TABLES[@]}"; do
  [[ -f "$DUMP_DIR/mbdump/$t" ]] || die "missing dump file for table '$t' -- not in this dump?"
done

# --------------------------------------------------------------- 3. ddl
# The dump files are headerless TSV; column ORDER is the declaration order in
# CreateTables.sql for THIS schema sequence. A mismatched ref silently loads
# every column into the wrong slot, so validate before trusting it.
if stage_done ddl; then log "ddl: already done"; else
  RAW="https://raw.githubusercontent.com/metabrainz/musicbrainz-server/$MB_SERVER_REF"
  log "fetching DDL from musicbrainz-server@$MB_SERVER_REF"
  curl -fsS -m 60 -o "$DUMP_DIR/CreateTables.sql" "$RAW/admin/sql/CreateTables.sql"
  curl -fsS -m 60 -o "$DUMP_DIR/CreateTypes.sql"  "$RAW/admin/sql/CreateTypes.sql"

  UPSTREAM_SEQ=$(curl -fsS -m 60 "$RAW/admin/sql/updates/schema-change/README" 2>/dev/null | head -1 || true)
  log "extracting CREATE TABLE blocks for our ${#TABLES[@]} tables"
  python3 "$(dirname "$0")/extract_ddl.py" \
      --create-tables "$DUMP_DIR/CreateTables.sql" \
      --dump-dir "$DUMP_DIR/mbdump" \
      --out "$DUMP_DIR/subset.sql" \
      --tables "${TABLES[@]}" \
    || die "DDL extraction/validation failed -- pin MB_SERVER_REF to the tag matching schema sequence $SCHEMA_SEQUENCE and rerun with --force-stage ddl"

  log "creating schema $SCHEMA"
  psql_ -c "CREATE SCHEMA IF NOT EXISTS $SCHEMA;"
  # Types are global (public); harmless to re-run, and existing ones error.
  psql_soft < "$DUMP_DIR/CreateTypes.sql" >/dev/null 2>&1 || true
  { echo "SET search_path = $SCHEMA, public;"; cat "$DUMP_DIR/subset.sql"; } | psql_
  mark_done ddl
fi

# --------------------------------------------------------------- 4. copy
if stage_done copy; then log "copy: already done"; else
  for t in "${TABLES[@]}"; do
    if [[ -f "$STATE_DIR/copy.$t.done" ]]; then continue; fi
    rows=$(wc -l < "$DUMP_DIR/mbdump/$t")
    log "copy $t ($rows rows)"
    psql_ -c "SET search_path = $SCHEMA, public; TRUNCATE $t;" >/dev/null
    # Server-side COPY, not \copy: the server reads the bind-mounted dump
    # directly instead of streaming it through the client, which is faster and
    # works identically whether psql is on the host or in the container.
    # $PGUSER is the POSTGRES_USER and therefore superuser, so it may read
    # server-side files.
    psql_ -c "SET search_path = $SCHEMA, public; COPY $t FROM '$(cpath "$DUMP_DIR/mbdump/$t")'"
    touch "$STATE_DIR/copy.$t.done"
  done
  mark_done copy
fi

# --------------------------------------------------------------- 5. index
# Only the indexes coda's four query shapes need. Running MB's own
# CreateIndexes.sql builds hundreds we never use and dominates import time.
if stage_done index; then log "index: already done"; else
  # Primary keys first. extract_ddl.py emits columns only -- no constraints --
  # so without this every join onto an `id` column (release.id, medium.id,
  # release_group.id, recording.id ...) is a sequential scan. Measured cost of
  # omitting them: label->release-groups 413ms, series->release-groups 827ms,
  # against a 100ms budget.
  log "adding primary keys"
  psql_ <<SQL
DO \$\$
DECLARE t record;
BEGIN
  FOR t IN
    SELECT c.relname
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = '$SCHEMA'
      AND c.relkind = 'r'
      AND EXISTS (SELECT 1 FROM information_schema.columns
                   WHERE table_schema = '$SCHEMA'
                     AND table_name = c.relname
                     AND column_name = 'id')
      AND NOT EXISTS (SELECT 1 FROM pg_constraint pc
                       WHERE pc.conrelid = c.oid AND pc.contype = 'p')
  LOOP
    EXECUTE format('ALTER TABLE $SCHEMA.%I ADD PRIMARY KEY (id)', t.relname);
  END LOOP;
END \$\$;
SQL

  log "building indexes"
  psql_ <<SQL
SET search_path = $SCHEMA, public;
CREATE UNIQUE INDEX IF NOT EXISTS ux_artist_gid        ON artist (gid);
CREATE UNIQUE INDEX IF NOT EXISTS ux_label_gid         ON label (gid);
CREATE UNIQUE INDEX IF NOT EXISTS ux_release_group_gid ON release_group (gid);
CREATE UNIQUE INDEX IF NOT EXISTS ux_release_gid       ON release (gid);
CREATE UNIQUE INDEX IF NOT EXISTS ux_series_gid        ON series (gid);

-- (b) label -> releases -> release groups
CREATE INDEX IF NOT EXISTS ix_release_label_label ON release_label (label);
CREATE INDEX IF NOT EXISTS ix_release_rg          ON release (release_group);

-- (c) series -> release groups / releases
CREATE INDEX IF NOT EXISTS ix_lrgs_entity1 ON l_release_group_series (entity1);
CREATE INDEX IF NOT EXISTS ix_lrs_entity1  ON l_release_series (entity1);

-- (d) release group -> releases -> mediums -> tracks (+ lengths)
CREATE INDEX IF NOT EXISTS ix_medium_release ON medium (release);
CREATE INDEX IF NOT EXISTS ix_track_medium   ON track (medium);
CREATE INDEX IF NOT EXISTS ix_rgstj_rg       ON release_group_secondary_type_join (release_group);
CREATE INDEX IF NOT EXISTS ix_release_country_release ON release_country (release);
-- Both date tables, not just the big one: first_year unions them, and an
-- unindexed release_unknown_country (475k rows) gets seq-scanned once per
-- release -- measured at 3.1s for a single label's worth of groups.
CREATE INDEX IF NOT EXISTS ix_release_unknown_country_release ON release_unknown_country (release);

-- artist watches
CREATE INDEX IF NOT EXISTS ix_acn_artist     ON artist_credit_name (artist);
CREATE INDEX IF NOT EXISTS ix_rg_ac          ON release_group (artist_credit);
CREATE INDEX IF NOT EXISTS ix_artist_alias   ON artist_alias (artist);
SQL
  mark_done index
fi

# --------------------------------------------------------------- 5b. late indexes
# Indexes added after the `index` stage first shipped. They live outside it
# because a replica imported earlier has index.done and would never get them;
# this block has no marker and runs every time, and IF NOT EXISTS makes a
# re-run a catalogue lookup. Add future indexes here, not to `index`.
log "ensuring late indexes"
psql_ <<SQL
SET search_path = $SCHEMA, public;
-- release -> its labels and catalogue numbers (album page). Without it each
-- release seq-scans 5M release_label rows: 7.1 s for a 16-release group.
CREATE INDEX IF NOT EXISTS ix_release_label_release ON release_label (release);
-- credit -> credited artists. The dump gives artist_credit_name no primary
-- key, so without this every credit lookup seq-scans 7.3M rows (2.2 s cold).
CREATE INDEX IF NOT EXISTS ix_acn_artist_credit ON artist_credit_name (artist_credit, position);
-- Artist search's exact and prefix branches. Through the trigram index an
-- exact "the" rechecked 135k rows (300 ms warm, 4.6 s cold); this is 0.03 ms.
-- text_pattern_ops so LIKE 'prefix%' can use it as well as equality.
CREATE INDEX IF NOT EXISTS ix_artist_lower_name ON artist (lower(name) text_pattern_ops);
SQL
# The planner needs statistics on the lower(name) expression to choose that
# index; ANALYZE of one table takes about a second.
psql_ -c "SET search_path = $SCHEMA, public; ANALYZE artist;" >/dev/null

# --------------------------------------------------------------- 6. search
# 'simple', never 'english': stemming actively harms a multilingual catalogue.
# pg_trgm is what makes CJK findable -- tsvector 'simple' tokenises CJK as one
# blob, so 深草彰 is unreachable without trigrams.
if stage_done search; then log "search: already done"; else
  log "building search indexes (tsvector + trigram)"
  psql_ <<SQL
SET search_path = $SCHEMA, public;
CREATE EXTENSION IF NOT EXISTS pg_trgm;
ALTER TABLE artist ADD COLUMN IF NOT EXISTS ts tsvector
  GENERATED ALWAYS AS (to_tsvector('simple', name || ' ' || sort_name)) STORED;
ALTER TABLE release_group ADD COLUMN IF NOT EXISTS ts tsvector
  GENERATED ALWAYS AS (to_tsvector('simple', name)) STORED;
CREATE INDEX IF NOT EXISTS ix_artist_ts ON artist USING gin (ts);
CREATE INDEX IF NOT EXISTS ix_rg_ts     ON release_group USING gin (ts);
CREATE INDEX IF NOT EXISTS ix_artist_trgm ON artist USING gin (name gin_trgm_ops);
CREATE INDEX IF NOT EXISTS ix_rg_trgm     ON release_group USING gin (name gin_trgm_ops);
SQL
  mark_done search
fi

# --------------------------------------------------------------- 7. finalize
if stage_done finalize; then log "finalize: already done"; else
  log "ANALYZE"
  psql_ -c "SET search_path = $SCHEMA, public; ANALYZE;"
  log "row counts:"
  for t in artist label release_group release medium track recording series; do
    printf '  %-16s %s\n' "$t" "$(psql_ -tAc "SELECT count(*) FROM $SCHEMA.$t")"
  done
  mark_done finalize
fi

# --------------------------------------------------------------- 8. derive
# Tables coda computes from the loaded data (ADR 0009). After finalize, and
# with its own marker, so a replica imported before this stage existed gets
# its derived tables on the next run instead of needing a reimport.
if stage_done derive; then log "derive: already done"; else
  log "deriving tables (scripts/mb-derived.sql)"
  { echo "SET search_path = $SCHEMA, public;"; cat "$(dirname "$0")/mb-derived.sql"; } | psql_
  mark_done derive
fi

# --------------------------------------------------------------- 9. switch
if (( SWITCH )); then
  log "switching search_path to $SCHEMA"
  psql_ -c "ALTER ROLE $PGUSER SET search_path = $SCHEMA, public;"

  if (( DROP_OLD )); then
    OLD_SCHEMAS=$(psql_ -tAc "SELECT nspname FROM pg_namespace WHERE nspname LIKE 'mb_%' AND nspname <> '$SCHEMA' ORDER BY nspname;")
    if [[ -n "$OLD_SCHEMAS" ]]; then
      for old in $OLD_SCHEMAS; do
        log "dropping old schema $old"
        psql_ -c "DROP SCHEMA $old CASCADE;"
      done
    fi
  fi

  cat <<EOF

$SCHEMA is now LIVE.

search_path switched: ALTER ROLE $PGUSER SET search_path = $SCHEMA, public;
EOF
  if (( DROP_OLD )); then
    echo "Old schemas dropped."
  else
    echo "Keep the previous schema until you are confident, then:  DROP SCHEMA <old> CASCADE;"
  fi
else
  cat <<EOF

$SCHEMA is loaded but NOT yet live.

Point coda at it (atomic; rollback is the same statement with the old schema):

    ALTER ROLE $PGUSER SET search_path = $SCHEMA, public;

The app never names a schema, so this is the only switch. Keep the previous
schema until you are confident, then:  DROP SCHEMA <old> CASCADE;
EOF
fi

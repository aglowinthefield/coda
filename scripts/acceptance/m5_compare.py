#!/usr/bin/env python3
"""M5 parallel run (#23): coda's grabs against soularr's, and every duplicate download.

Both systems drive one slskd.  slskd's transfers.db is the shared record of what
was actually downloaded: coda enqueues through `POST .../batches`, so its
transfers carry a BatchId equal to `grab.batch_id` (slskd stores it upper-case);
soularr uses the per-user enqueue and its transfers have no BatchId.  soularr's
intent comes from its grab_attempts.json (Lidarr album id -> last enqueue, local
time), mapped to release groups through lidarr.db.

A duplicate download, any of which fails the run (exit 1):
  cross-system  a release group coda grabbed that soularr also enqueued in the window
  coda repeat   a release group with two or more coda batches that fully downloaded
  owned         coda grabbed a release group beets already held at enqueue time
  same file     a (peer, file) coda downloaded that was also downloaded again
                (by either system) in the window
soularr's own repeats are reported as context, not failures.

Inputs are read-only.  transfers.db is 2 GB and written constantly, so
`sqlite3 .backup` restarts forever; open the live file (mode=ro) or `cp` it with
its -wal.  Pass --baseline with an earlier copy of grab_attempts.json to count
soularr re-enqueues since then.

    python3 scripts/acceptance/m5_compare.py --since 2026-11-04 \
        --coda ~/code/coda/coda.db \
        --transfers /kura/slskd-app/data/transfers.db \
        --lidarr /tmp/m5/lidarr.db \
        --attempts ~/docker/mochis/soularr/grab_attempts.json \
        --beets ~/.config/beets/library.db \
        [--baseline ~/code/coda/m5/grab_attempts-2026-11-04.json]
"""

import os
import argparse
import json
import sqlite3
import subprocess
import sys
from collections import defaultdict
from datetime import datetime, timezone
from zoneinfo import ZoneInfo

SOULARR_TZ = ZoneInfo("America/New_York")  # the soularr container's TZ
SUCCEEDED = "Completed, Succeeded"
SHOW = 15


def ro(path):
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True)


def utc(s):
    """An RFC 3339 instant from coda (nanosecond fraction, trailing Z)."""
    s = s.rstrip("Z")
    head, _, frac = s.partition(".")
    return datetime.fromisoformat(f"{head}.{frac[:6]}" if frac else head).replace(tzinfo=timezone.utc)


def slskd_time(dt):
    """slskd's RequestedAt format: naive UTC, space-separated, sorts as text."""
    return dt.astimezone(timezone.utc).strftime("%Y-%m-%d %H:%M:%S")


def mb_names(rgs):
    """Artist - title for each release group, from the replica."""
    if not rgs:
        return {}
    ids = ",".join(f"'{r}'" for r in rgs)
    sql = f"""SELECT rg.gid, ac.name || ' - ' || rg.name FROM release_group rg
              JOIN artist_credit ac ON ac.id = rg.artist_credit
              WHERE rg.gid IN ({ids});"""
    out = subprocess.run(
        ["docker", "run", "--rm", "-i", "--network", "host", "postgres:17", "psql", os.environ["CODA_MB_URL"], "-v", "ON_ERROR_STOP=1",
         "-tA", "-F", "\t"],
        input=sql, capture_output=True, text=True,
    )
    if out.returncode:
        sys.exit(f"psql failed: {out.stderr}")
    return dict(line.split("\t", 1) for line in out.stdout.splitlines() if line)


def show(title, rows):
    print(f"\n{title}: {len(rows)}")
    for r in rows[:SHOW]:
        print(f"  {r}")
    if len(rows) > SHOW:
        print(f"  ... {len(rows) - SHOW} more")


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--since", required=True, help="window start, ISO date or instant (UTC)")
    p.add_argument("--coda", required=True)
    p.add_argument("--transfers", required=True)
    p.add_argument("--lidarr", required=True)
    p.add_argument("--attempts", required=True)
    p.add_argument("--beets", required=True)
    p.add_argument("--baseline")
    a = p.parse_args()

    since = datetime.fromisoformat(a.since)
    since = since.replace(tzinfo=since.tzinfo or timezone.utc)
    coda, xfers, lidarr, beets = ro(a.coda), ro(a.transfers), ro(a.lidarr), ro(a.beets)
    print(f"window: since {since.isoformat()}")

    # --- coda's grabs, and what slskd did with each batch -------------------
    grabs = [dict(zip(("id", "rg", "batch", "state", "enqueued"), r)) for r in coda.execute(
        "SELECT g.id, w.rg_mbid, g.batch_id, g.state, g.enqueued_at "
        "FROM grab g JOIN wanted w ON w.id = g.wanted_id")]
    grabs = [g for g in grabs if utc(g["enqueued"]) >= since]
    batch_of = {g["batch"].upper(): g for g in grabs}

    rows = xfers.execute(
        "SELECT Username, Filename, BatchId, StateDescription, Size, RequestedAt "
        "FROM Transfers WHERE Direction = 'Download' AND RequestedAt >= ?",
        (slskd_time(since),)).fetchall()
    side = {"coda": [0, 0], "other batch": [0, 0], "soularr/manual": [0, 0]}
    batch_files = defaultdict(lambda: [0, 0])  # batch -> [files, succeeded]
    file_hits = defaultdict(list)  # (peer, file) -> owners of each succeeded download
    for user, name, batch, state, size, _ in rows:
        b = (batch or "").upper()
        owner = "coda" if b in batch_of else "other batch" if b else "soularr/manual"
        if b in batch_of:
            batch_files[b][0] += 1
            batch_files[b][1] += state == SUCCEEDED
        if state == SUCCEEDED:
            side[owner][0] += 1
            side[owner][1] += size
            file_hits[(user, name)].append(owner)

    print("\nsucceeded downloads in window (files, GiB):")
    for owner, (n, size) in side.items():
        print(f"  {owner:15} {n:6}  {size / 2**30:8.2f}")
    print("  ('other batch' is a coda batch from another coda.db, e.g. an acceptance scratch run)")

    # --- soularr's enqueues ---------------------------------------------------
    attempts = json.load(open(a.attempts))
    lidarr_rg = dict(lidarr.execute("SELECT Id, ForeignAlbumId FROM Albums"))
    soularr = {}  # rg -> "artist - title"
    unmapped = []
    for album_id, e in attempts.items():
        last = datetime.fromisoformat(e["last_attempt"]).replace(tzinfo=SOULARR_TZ)
        if last < since:
            continue
        rg = lidarr_rg.get(int(album_id))
        if rg is None:
            unmapped.append(f"lidarr album {album_id}: {e['artist']} - {e['title']}")
        else:
            soularr[rg] = f"{e['artist']} - {e['title']}"

    coda_rgs = defaultdict(list)
    for g in grabs:
        coda_rgs[g["rg"]].append(g)
    names = mb_names(sorted(set(coda_rgs)))
    name = lambda rg: names.get(rg) or soularr.get(rg) or rg  # noqa: E731

    print(f"\ncoda grabs: {len(grabs)} over {len(coda_rgs)} release groups")
    print(f"soularr enqueued: {len(soularr)} release groups (+{len(unmapped)} not in lidarr.db)")
    show("coda only", sorted(name(r) for r in set(coda_rgs) - set(soularr)))
    show("soularr only", sorted(soularr[r] for r in set(soularr) - set(coda_rgs)))
    for u in unmapped:
        print(f"  unmapped {u}")

    # --- duplicates -------------------------------------------------------------
    dups = {}
    dups["cross-system: coda grabbed what soularr also enqueued"] = sorted(
        f"{name(r)} [{r}]" for r in set(coda_rgs) & set(soularr))

    def downloaded(g):
        files, ok = batch_files.get(g["batch"].upper(), (0, 0))
        return files > 0 and files == ok

    repeats, resourced = [], []
    for rg, gs in coda_rgs.items():
        done = [g for g in gs if downloaded(g)]
        if len(done) > 1:
            repeats.append(f"{name(rg)}: grabs {', '.join(str(g['id']) for g in done)} all downloaded")
        elif len(gs) > 1:
            resourced.append(f"{name(rg)}: grabs " + ", ".join(
                f"{g['id']} ({g['state']})" for g in sorted(gs, key=lambda g: g["id"])))
    dups["coda repeat: one release group fully downloaded twice"] = sorted(repeats)

    owned_at = {}
    if coda_rgs:
        q = ",".join("?" * len(coda_rgs))
        for rg, added in beets.execute(
                f"SELECT mb_releasegroupid, min(added) FROM albums "
                f"WHERE mb_releasegroupid IN ({q}) GROUP BY 1", list(coda_rgs)):
            owned_at[rg] = datetime.fromtimestamp(added, timezone.utc)
    dups["owned: coda grabbed a release group beets already held"] = sorted(
        f"grab {g['id']} {name(g['rg'])}: in beets since {owned_at[g['rg']]:%Y-%m-%d}"
        for g in grabs if g["rg"] in owned_at and owned_at[g["rg"]] < utc(g["enqueued"]))

    same_file = [(k, v) for k, v in file_hits.items() if len(v) > 1]
    dups["same file: a coda download fetched more than once"] = sorted(
        f"{u} {f} ({', '.join(v)})" for (u, f), v in same_file if "coda" in v)

    print("\n== duplicate downloads ==")
    for title, found in dups.items():
        show(title, found)

    print("\n== context, not failures ==")
    show("coda re-sourced (one release group, several grabs, at most one downloaded)", sorted(resourced))
    soularr_repeat = [(k, v) for k, v in same_file if "coda" not in v]
    print(f"\nsoularr/manual files downloaded more than once: {len(soularr_repeat)} files, "
          f"{sum(len(v) - 1 for _, v in soularr_repeat)} extra downloads")
    if a.baseline:
        before = json.load(open(a.baseline))
        again = sorted(
            f"{e['artist']} - {e['title']}: {e['attempts'] - before.get(k, {}).get('attempts', 0)} enqueues"
            for k, e in attempts.items()
            if e["attempts"] - before.get(k, {}).get("attempts", 0) > 1)
        show("soularr albums enqueued more than once since the baseline", again)

    failed = sum(len(v) for v in dups.values())
    print(f"\n{'FAIL' if failed else 'PASS'}: {failed} duplicate download(s) involving coda")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()

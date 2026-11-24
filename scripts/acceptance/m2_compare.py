#!/usr/bin/env python3
"""M2 acceptance (#8): coda's discovery wanted set against Lidarr's missing list.

Inputs are copies, never the live files:
  CODA   coda.db after a discovery-only run (wanted emptied first)
  LIDARR lidarr.db (sqlite .backup of the live one)
  BEETS  beets library.db, opened read-only

Lidarr's list is "monitored album of a monitored artist with no track files",
the same definition data/seed-wanted.tsv was exported with.  Each side's
extras are classified by the first explanation that fits, using the MB
replica (psql on CODA_MB_URL) for labels and types.

    python3 scripts/acceptance/m2_compare.py /tmp/acc/disc.db /tmp/acc/lidarr.db \
        ~/.config/beets/library.db [/tmp/acc/coda-orig.db data/seed-wanted.tsv]
"""

import os
import hashlib
import json
import sqlite3
import subprocess
import sys
from collections import Counter, defaultdict

SAMPLES = 10


def mb(sql):
    out = subprocess.run(
        ["docker", "run", "--rm", "-i", "--network", "host", "postgres:17", "psql", os.environ["CODA_MB_URL"], "-v", "ON_ERROR_STOP=1",
         "-tA", "-F", "\t"],
        input=sql, capture_output=True, text=True,
    )
    if out.returncode:
        sys.exit(f"psql failed: {out.stderr}")
    out = out.stdout
    return [line.split("\t") for line in out.splitlines() if line]


def in_list(ids):
    return ",".join(f"'{i}'" for i in ids)


def sample(ids):
    return sorted(ids, key=lambda i: hashlib.sha1(i.encode()).hexdigest())[:SAMPLES]


def main(coda_path, lidarr_path, beets_path, prod_path=None, seed_tsv="data/seed-wanted.tsv"):
    coda = sqlite3.connect(f"file:{coda_path}?mode=ro", uri=True)
    lidarr = sqlite3.connect(f"file:{lidarr_path}?mode=ro", uri=True)
    beets = sqlite3.connect(f"file:{beets_path}?mode=ro", uri=True)

    watches = coda.execute("SELECT id, kind, mbid, name, filters FROM watch WHERE enabled").fetchall()
    label_watch = {m: n for _, k, m, n, _ in watches if k == "label"}
    filters = json.loads(next(f for _, k, *_, f in watches if k == "label"))
    wanted = {r: w for r, w in coda.execute(
        "SELECT w.rg_mbid, wt.name FROM wanted w JOIN watch wt ON wt.id = w.source_watch_id")}

    lidarr_all = {}
    for rg, title, mon, amon, files, artist, rdate in lidarr.execute("""
        SELECT al.ForeignAlbumId, al.Title, al.Monitored, ar.Monitored,
               (SELECT count(*) FROM TrackFiles tf WHERE tf.AlbumId = al.Id),
               am.Name, al.ReleaseDate
        FROM Albums al
        JOIN ArtistMetadata am ON am.Id = al.ArtistMetadataId
        LEFT JOIN Artists ar ON ar.ArtistMetadataId = al.ArtistMetadataId"""):
        lidarr_all[rg] = dict(title=title, monitored=mon, artist_monitored=amon,
                              files=files, artist=artist, date=rdate)
    missing = {rg for rg, a in lidarr_all.items()
               if a["monitored"] and a["artist_monitored"] and a["files"] == 0}

    coda_set = set(wanted)
    both, coda_only, lidarr_only = coda_set & missing, coda_set - missing, missing - coda_set
    print(f"coda discovery wanted: {len(coda_set)}")
    print(f"lidarr monitored+missing: {len(missing)}")
    print(f"overlap: {len(both)}  coda-only: {len(coda_only)}  lidarr-only: {len(lidarr_only)}\n")

    # MB facts for every id on either side.
    ids = sorted(coda_only | lidarr_only | both)
    facts = {}
    for gid, new_gid, name, artist, ptype, stypes, labels, statuses, va, releases in mb(f"""
        WITH ids(gid) AS (SELECT unnest(ARRAY[{in_list(ids)}]::uuid[])),
        rg AS (
          -- The replica carries no gid_redirect table, so a merged id
          -- shows up as "not in MB replica".
          SELECT ids.gid AS asked, g.id
          FROM ids
          LEFT JOIN release_group g ON g.gid = ids.gid)
        SELECT rg.asked, g.gid, g.name, ac.name, coalesce(pt.name, ''),
          coalesce((SELECT string_agg(st.name, ',') FROM release_group_secondary_type_join j
                    JOIN release_group_secondary_type st ON st.id = j.secondary_type
                    WHERE j.release_group = g.id), ''),
          coalesce((SELECT string_agg(DISTINCT l.gid::text, ',') FROM release re
                    JOIN release_label rl ON rl.release = re.id JOIN label l ON l.id = rl.label
                    WHERE re.release_group = g.id), ''),
          coalesce((SELECT string_agg(DISTINCT rs.name, ',') FROM release re
                    JOIN release_status rs ON rs.id = re.status
                    WHERE re.release_group = g.id), ''),
          (ac.id = 1)::text,
          coalesce((SELECT string_agg(re.gid::text, ',') FROM release re
                    WHERE re.release_group = g.id), '')
        FROM rg
        LEFT JOIN release_group g ON g.id = rg.id
        LEFT JOIN release_group_primary_type pt ON pt.id = g.type
        LEFT JOIN artist_credit ac ON ac.id = g.artist_credit;
        """):
        facts[gid] = dict(gid=new_gid, name=name, artist=artist, ptype=ptype,
                          stypes=[s for s in stypes.split(",") if s],
                          labels=[l for l in labels.split(",") if l],
                          statuses=statuses, va=va == "true",
                          releases=[r for r in releases.split(",") if r])

    beets_rgs = {r for (r,) in beets.execute("SELECT mb_releasegroupid FROM albums WHERE mb_releasegroupid != ''")}
    beets_rels = {r for (r,) in beets.execute("SELECT mb_albumid FROM albums WHERE mb_albumid != ''")}

    def owned(rg):
        f = facts.get(rg, {})
        return rg in beets_rgs or f.get("gid") in beets_rgs or any(r in beets_rels for r in f.get("releases", []))

    def type_ok(f):
        if f["ptype"] not in filters["primary"]:
            return f"primary type {f['ptype'] or 'none'}"
        bad = [s for s in f["stypes"] if s in filters["excluded_secondary"]]
        if bad:
            return f"secondary {'+'.join(bad)}"
        if filters.get("official_only") and "Official" not in f["statuses"].split(","):
            return f"status {f['statuses'] or 'none'}"
        if filters.get("exclude_various_artists") and f["va"]:
            return "Various Artists"
        return None

    def why_lidarr_only(rg):
        f = facts.get(rg)
        if not f or not f["gid"]:
            return "not in MB replica", ""
        if f["gid"] != rg:
            if f["gid"] in coda_set:
                return "MB redirect; coda wants the new id", f["gid"]
            rg = f["gid"]
        on = [label_watch[l] for l in f["labels"] if l in label_watch]
        if owned(rg):
            return "owned in beets (Lidarr has no track files for it)", ",".join(on)
        if not on:
            return "no release on a watched label (artist monitoring / seed)", ""
        t = type_ok(f)
        if t:
            return f"watched label, filtered: {t.split(' ')[0] if not t.startswith('Various') else t}", f"{','.join(on)}: {t}"
        return "UNEXPLAINED", ",".join(on)

    def why_coda_only(rg):
        a = lidarr_all.get(rg)
        if a is None:
            return "not in Lidarr at all", ""
        if a["files"]:
            return "Lidarr has track files (beets does not own it)", f"{a['files']} files"
        if not a["artist_monitored"]:
            return "in Lidarr, artist unmonitored", ""
        return "in Lidarr, album unmonitored", ""

    for title, side, why in (("lidarr-only", lidarr_only, why_lidarr_only),
                             ("coda-only", coda_only, why_coda_only)):
        cats = defaultdict(list)
        for rg in side:
            cat, detail = why(rg)
            cats[cat].append((rg, detail))
        print(f"## {title}: {len(side)}")
        for cat, items in sorted(cats.items(), key=lambda kv: -len(kv[1])):
            print(f"  {len(items):>5}  {cat}")
        if title == "lidarr-only":
            sub = Counter(d.split(": ")[1] for rg, d in sum(
                (v for k, v in cats.items() if k.startswith("watched label")), []))
            for k, n in sub.most_common():
                print(f"         {n:>4}  {k}")
        print(f"\n### {SAMPLES} sampled {title} (sha1 order)")
        detail = dict(sum(cats.values(), []))
        for rg in sample(side):
            f = facts.get(rg) or {}
            a = lidarr_all.get(rg) or {}
            artist = a.get("artist") or f.get("artist") or "?"
            name = a.get("title") or f.get("name") or "?"
            print(f"  {rg}  {artist} - {name} [{f.get('ptype','?')}{'+' + '+'.join(f['stypes']) if f.get('stypes') else ''}]"
                  f"  => {why(rg)[0]}{'  (' + detail[rg] + ')' if detail.get(rg) else ''}"
                  + (f"  [watch {wanted[rg]}]" if rg in wanted else ""))
        print()

    # Watches were never meant to regenerate the artist-monitoring list: that
    # came over once as the seed.  How much of Lidarr-only does it cover?
    if prod_path:
        prod = sqlite3.connect(f"file:{prod_path}?mode=ro", uri=True)
        seed = {r for (r,) in prod.execute("SELECT rg_mbid FROM wanted WHERE source = 'seed'")}
        prod_watch = {r for (r,) in prod.execute("SELECT rg_mbid FROM wanted WHERE source = 'watch'")}
        tsv = {l.split("\t")[0] for l in open(seed_tsv) if not l.startswith("#")}
        added = dict(lidarr.execute("SELECT ForeignAlbumId, Added FROM Albums"))
        rest = lidarr_only - seed
        print("## against the production coda.db")
        print(f"  discovery set within production wanted: {len(coda_set & (seed | prod_watch))}/{len(coda_set)}")
        print(f"  lidarr-only already wanted via the seed import: {len(lidarr_only & seed)}")
        print(f"  lidarr-only not seeded: {len(rest)}")
        print(f"    in seed-wanted.tsv but owned in beets at seed time: {len(rest & tsv)}")
        print(f"    absent from the tsv (export 2026-09-15): {len(rest - tsv)}, "
              f"of which added to Lidarr after it: "
              f"{sum(1 for r in rest - tsv if (added.get(r) or '') > '2026-09-15')}")
        print()

    print("## overlap sample")
    for rg in sample(both):
        a = lidarr_all[rg]
        print(f"  {rg}  {a['artist']} - {a['title']}  [watch {wanted[rg]}]")


if __name__ == "__main__":
    main(*sys.argv[1:])

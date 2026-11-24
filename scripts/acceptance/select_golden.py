#!/usr/bin/env python3
"""Pick the M3 golden 50 from the beets library, deterministically.

Strata (issue #17): 20 from watched small labels (one per label), 10 CJK,
10 multi-disc, 5 mainstream-label, 5 from the rest.  Within a stratum the
order is sha1(mb_releasegroupid), so the pick is stable across runs and
uncorrelated with names.  Albums missing from the MB replica are skipped
(checked through psql on `CODA_MB_URL`), as are compilations.

Usage: select_golden.py BEETS_DB WATCH_LABELS_FILE > golden50.tsv
"""
import os
import hashlib, re, sqlite3, subprocess, sys

beets, labels_file = sys.argv[1], sys.argv[2]
watched = [l.strip() for l in open(labels_file) if l.strip()]
MAINSTREAM = ["Warp", "Virgin", "4AD", "Matador", "Columbia", "Atlantic",
              "Domino", "Island", "Polydor", "Epic"]
CJK = re.compile(r"[\u3040-\u30ff\u3400-\u4dbf\u4e00-\u9fff\uac00-\ud7af]")

db = sqlite3.connect(f"file:{beets}?mode=ro", uri=True)
rows = db.execute(
    "SELECT mb_releasegroupid, albumartist, album, label, disctotal FROM albums "
    "WHERE mb_releasegroupid != '' AND comp = 0 AND albumartist NOT LIKE 'Various%'"
).fetchall()
# One beets album per release group.
seen, albums = set(), []
for r in sorted(rows, key=lambda r: hashlib.sha1(r[0].encode()).hexdigest()):
    if r[0] not in seen:
        seen.add(r[0]); albums.append(r)

def in_mb(rgs):
    ids = ",".join(f"'{g}'" for g in rgs)
    out = subprocess.run(
        ["docker", "run", "--rm", "-i", "--network", "host", "postgres:17", "psql", os.environ["CODA_MB_URL"], "-tA"],
        input=f"SELECT gid FROM release_group WHERE gid::text IN ({ids});",
        capture_output=True, text=True, check=True).stdout
    return {l.strip() for l in out.splitlines() if l.strip()}

known = in_mb([a[0] for a in albums])
albums = [a for a in albums if a[0] in known]

picked, used = [], set()
def take(stratum, pred, n, per_label=False):
    labels = set()
    for a in albums:
        if len([p for p in picked if p[0] == stratum]) >= n:
            return
        if a[0] in used or not pred(a):
            continue
        if per_label and a[3] in labels:
            continue
        labels.add(a[3]); used.add(a[0]); picked.append((stratum, a))

take("small_label", lambda a: a[3] in watched, 20, per_label=True)
take("cjk", lambda a: CJK.search(a[1] + a[2]), 10)
take("multi_disc", lambda a: (a[4] or 0) > 1, 10)
take("mainstream", lambda a: a[3] in MAINSTREAM, 5, per_label=True)
take("other", lambda a: True, 5)

print("# rg_mbid\tartist\talbum\tstratum\tlabel\tdisctotal")
for stratum, (rg, artist, album, label, discs) in picked:
    print(f"{rg}\t{artist}\t{album}\t{stratum}\t{label}\t{discs}")

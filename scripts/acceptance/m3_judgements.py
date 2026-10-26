#!/usr/bin/env python3
"""Write crates/coda-slskd/tests/fixtures/live/judgements.json (M3, #17).

The judgement itself was manual: each album's top-1 folder was read against
MB (track count, per-track durations, folder name) in docs/acceptance/m3.md.
This script records it in a form the offline regression test can use, and
widens "correct" past the one folder that happened to rank first, so a
reshuffle among equally right folders is not a regression:

- the manually judged top-1 folder, unless listed in WRONG below;
- every other stored folder whose reasons say all of its tracks matched a
  release of the RG within 5 s, its file count is that release's, and its
  folder name is at least 0.9 similar to the title, and whose full listing
  was read (`directory_enumerated`).  The name and listing tests keep
  one-track singles from accepting any folder that holds the song (radio
  rips, remix albums seen through one search hit).

    python3 scripts/acceptance/m3_judgements.py /tmp/acc/golden.db [/tmp/acc/golden-rerun.db ...]

Later databases override earlier ones per rg_mbid (the New Order rerun).
"""

import json
import re
import sqlite3
import sys
from pathlib import Path

LIVE = Path(__file__).resolve().parents[2] / "crates/coda-slskd/tests/fixtures/live"

# Top-1 folders judged wrong: (rg_mbid, username, folder).
WRONG = {
    # 理科棚 – 空気 EP: an unrelated Chicago-house EP, 2/4 durations within
    # 5 s by chance; below the floor, so it would not have been grabbed.
    ("b06199ed-057f-4cb7-9ff5-205e49e805ae", "DirimentCreeps",
     r"@@music\Techno\202607\DJ_Geto_Man-Chicago_Trax_EP-(UKR474)-WEB-2026-PTC"),
}

FULL = re.compile(r"^(\d+)/(\d+) tracks within 5s")
SIM = re.compile(r"similarity (\d\.\d+)$")


def main(*dbs):
    tops, sets = {}, {}
    for path in dbs:
        db = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
        db.row_factory = sqlite3.Row
        for w in db.execute("SELECT id, rg_mbid FROM wanted"):
            att = db.execute("SELECT id FROM attempt WHERE wanted_id = ? ORDER BY id DESC LIMIT 1",
                             (w["id"],)).fetchone()
            if att is None:
                continue
            cands = db.execute("""SELECT * FROM candidate WHERE attempt_id = ?
                ORDER BY CASE verdict WHEN 'auto_grab' THEN 0 WHEN 'below_floor' THEN 1 ELSE 3 END,
                         score DESC, id""", (att["id"],)).fetchall()
            rg = w["rg_mbid"]
            tops[rg] = (cands[0]["username"], cands[0]["remote_folder"]) if cands else None
            ok = []
            for c in cands:
                codes = {r["code"]: r["detail"] for r in json.loads(c["reasons"])}
                m = FULL.match(codes.get("duration_match", ""))
                sim = SIM.search(codes.get("title_match", ""))
                if (m and m.group(1) == m.group(2) and "track_count_match" in codes
                        and "directory_enumerated" in codes and sim and float(sim.group(1)) >= 0.9):
                    ok.append((c["username"], c["remote_folder"]))
            sets[rg] = ok
    out = {}
    for rg, top in sorted(tops.items()):
        correct = list(sets[rg])
        if top and (rg, *top) not in WRONG and top not in correct:
            correct.insert(0, top)
        correct = [c for c in correct if (rg, *c) not in WRONG]
        out[rg] = {"correct": [list(c) for c in correct]}
    (LIVE / "judgements.json").write_text(json.dumps(out, ensure_ascii=False, indent=1) + "\n")
    print(f"{len(out)} albums, {sum(len(v['correct']) for v in out.values())} correct folders")


if __name__ == "__main__":
    main(*sys.argv[1:])

#!/usr/bin/env python3
"""M3 acceptance (#17): read the golden-50 capture back.

Inputs: the capture's coda.db (CODA_GOLDEN_DB) and the fixtures it wrote to
crates/coda-slskd/tests/fixtures/live/.  Prints, per album, what the
responses held and what was stored, the top candidate against MB for
judging, every slskd call made, and a deterministic sample of rejections.

    python3 scripts/acceptance/m3_report.py /tmp/acc/golden.db [section]

section: albums | wire | silent | rejections | judge  (default: all)
"""

import hashlib
import json
import re
import sqlite3
import sys
from collections import Counter
from pathlib import Path

LIVE = Path(__file__).resolve().parents[2] / "crates/coda-slskd/tests/fixtures/live"
AUDIO = {"flac", "mp3", "ogg", "opus", "m4a", "aac", "wav", "alac", "ape", "wv", "aiff", "dsf", "dff"}
# grouper::is_disc_folder, approximately: "CD1", "Disc 2", "disk 3".
DISC = re.compile(r"^(cd|dis[ck])\s*[-_]?\s*\d+\b", re.I)


def ext(f):
    e = f.get("extension") or ""
    return (e or f["filename"].rsplit(".", 1)[-1] if "." in f["filename"] else e).lower()


def group_folder(filename):
    parent = filename.rsplit("\\", 1)[0]
    head, _, last = parent.rpartition("\\")
    return head if head and DISC.match(last) else parent


def golden():
    rows = []
    for line in (LIVE / "golden50.tsv").read_text().splitlines():
        if line and not line.startswith("#"):
            rows.append(line.split("\t"))
    return rows


def load(rg):
    p = LIVE / f"{rg}.json"
    return json.loads(p.read_text()) if p.exists() else None


def responses(fx):
    """The responses of each search, in order, keyed by search text."""
    texts, out = {}, []
    for x in fx["exchanges"]:
        if x["method"] == "POST" and x["path"] == "/api/v0/searches":
            texts[x["request"]["id"]] = x["request"]["searchText"]
        elif x["path"].endswith("/responses"):
            sid = x["path"].split("/")[4]
            out.append((texts[sid], x["response"] or []))
    return out


def main(db_path, section=None):
    db = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    db.row_factory = sqlite3.Row
    show = lambda s: section in (None, s)
    wire = Counter()
    silent_rows = []
    rejections = []
    for rg, artist, album, stratum, *_ in golden():
        fx = load(rg)
        if fx is None:
            continue
        wire.update(re.sub(r"/[0-9a-f-]{36}", "/{id}", re.sub(r"/users/[^/]+/", "/users/{u}/", w))
                    for w in fx["wire"])
        att = db.execute("""SELECT a.* FROM attempt a JOIN wanted w ON w.id = a.wanted_id
                            WHERE w.rg_mbid = ? ORDER BY a.id DESC LIMIT 1""", (rg,)).fetchone()
        cands = db.execute("""SELECT * FROM candidate WHERE attempt_id = ?
            ORDER BY CASE verdict WHEN 'auto_grab' THEN 0 WHEN 'below_floor' THEN 1 ELSE 3 END,
                     score DESC, id""", (att["id"],)).fetchall()
        stored = {(c["username"], c["remote_folder"]) for c in cands}

        # In vs stored, for the query the pipeline stopped at.
        resp = responses(fx)
        raw, audio, locked = set(), set(), set()
        for _, rs in resp:
            for r in rs:
                for f in r.get("files") or []:
                    key = (r["username"], group_folder(f["filename"]))
                    raw.add(key)
                    if ext(f) in AUDIO:
                        audio.add(key)
                for f in r.get("lockedFiles") or []:
                    locked.add((r["username"], group_folder(f["filename"])))
        no_audio = raw - audio
        locked_only = locked - raw
        silent_rows.append((artist, album, len(raw), len(no_audio), len(locked_only),
                            len(audio), len(stored), len(audio - stored), len(stored - audio)))

        for c in cands:
            if c["verdict"] in ("rejected", "below_floor"):
                rejections.append((rg, artist, album, c))

        if show("albums") or show("judge"):
            subj = fx["subject"] or {}
            rels = subj.get("releases") or []
            counts = sorted({sum(len(m) for m in r["media"]) for r in rels})
            print(f"\n=== {rg} [{stratum}] {artist} - {album}")
            print(f"    MB track counts {counts}; queries {[t for t, _ in resp]}; "
                  f"outcome {att['outcome']}: {att['reason']}")
            verdicts = Counter(c["verdict"] for c in cands)
            print(f"    stored {len(cands)} {dict(verdicts)}")
            for c in cands[:3 if show("judge") else 1]:
                files = json.loads(c["files"])
                reasons = json.loads(c["reasons"])
                print(f"    -> {c['verdict']} {c['score']:.2f} {c['username']} | {c['remote_folder']}"
                      f" ({len(files)} files)")
                for r in reasons:
                    print(f"         {r['code']}: {r['detail']}")
                if show("judge"):
                    br = json.loads(c["score_breakdown"])
                    rel = next((r for r in rels if r["release_mbid"] == c["matched_release_mbid"]), None)
                    if rel:
                        mb_len = [l for m in rel["media"] for l in m]
                        print(f"         MB {rel['title']} {rel.get('country')} {rel.get('date')}: "
                              f"{[round(l / 1000) if l else None for l in mb_len]}")
                    print(f"         files {[(f['filename'].rsplit(chr(92), 1)[-1][:40], f.get('length')) for f in files[:25]]}")

    if show("wire"):
        print("\n## every slskd call made during the capture")
        for k, n in sorted(wire.items()):
            print(f"  {n:>6}  {k}")
    if show("silent"):
        print("\n## candidates in vs stored (per album)")
        print("  raw_folders no_audio locked_only grouped stored missing extra  album")
        tot = [0] * 7
        for artist, album, *n in silent_rows:
            tot = [a + b for a, b in zip(tot, n)]
            print(f"  {n[0]:>5} {n[1]:>8} {n[2]:>11} {n[3]:>7} {n[4]:>6} {n[5]:>7} {n[6]:>5}  {artist} - {album}")
        print(f"  {tot[0]:>5} {tot[1]:>8} {tot[2]:>11} {tot[3]:>7} {tot[4]:>6} {tot[5]:>7} {tot[6]:>5}  TOTAL")
    if show("rejections"):
        rejections.sort(key=lambda r: hashlib.sha1((r[0] + r[3]["username"] + r[3]["remote_folder"]).encode()).hexdigest())
        # 20 across albums: at most two per album, half rejected and half below_floor.
        picked, per = [], Counter()
        for want in ("rejected", "below_floor"):
            for rg, artist, album, c in rejections:
                if c["verdict"] == want and per[rg] < 2 and sum(p[3]["verdict"] == want for p in picked) < 10:
                    picked.append((rg, artist, album, c))
                    per[rg] += 1
        print(f"\n## {len(picked)} sampled of {len(rejections)} rejected/below_floor candidates")
        for i, (rg, artist, album, c) in enumerate(picked, 1):
            files = json.loads(c["files"])
            print(f"\n{i:>2}. {artist} - {album}: {c['verdict']} {c['score']:.2f}")
            print(f"    {c['username']} | {c['remote_folder']} ({len(files)} files)")
            for r in json.loads(c["reasons"]):
                print(f"      {r['code']} ({r['delta']:+.2f}): {r['detail']}")


if __name__ == "__main__":
    main(*sys.argv[1:])

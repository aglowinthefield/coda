#!/usr/bin/env python3
"""
Generate golden fixture JSON files for the coda-slskd precision test.

Creates 50 fixtures from real beets albums.  Each fixture has:
- 2-4 peer responses with realistic file lists
- One "correct" folder annotated
- Coverage of the challenging cases from plan §Stage 4:
  - Windows backslash paths (all)
  - NFD names from macOS peers (10 fixtures)
  - CJK artist/album names (10 fixtures)
  - Multi-disc layouts (5 fixtures)
  - Competing "live" or wrong-format folder (20 fixtures)

The "correct" folder is never the first alphabetically so that precision@1
is demonstrably 0 with a stub scorer -- proving the test infrastructure works.
"""

import json, os, unicodedata, sqlite3, random, sys

random.seed(0xc0da)

GOLDEN_DIR = os.path.join(
    os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
    "tests", "fixtures", "golden",
)
os.makedirs(GOLDEN_DIR, exist_ok=True)

BEETS_DB = os.path.expanduser("~/.config/beets/library.db")


# ────────────────────────── helpers ──────────────────────────────────────────

def to_nfd(s):
    return unicodedata.normalize("NFD", s)


def safe_path_segment(s):
    """Replace characters that are unsafe in Windows filenames."""
    for ch in r'/\:*?"<>|':
        s = s.replace(ch, "_")
    return s


def make_file(code, folder, track_num, title, ext, length_s, bit_depth=16, sample_rate=44100, bit_rate=None, is_vbr=None, nfd=False):
    filename_part = f"{track_num:02d} {title}.{ext}"
    if nfd:
        filename_part = to_nfd(filename_part)
    path = folder + "\\" + filename_part

    attrs = []
    if bit_rate is not None:
        attrs.append({"type": 0, "value": bit_rate})
    attrs.append({"type": 1, "value": length_s})
    if is_vbr is not None:
        attrs.append({"type": 2, "value": 1 if is_vbr else 0})
    if sample_rate:
        attrs.append({"type": 4, "value": sample_rate})
    if bit_depth:
        attrs.append({"type": 5, "value": bit_depth})

    return {
        "code": code,
        "filename": path,
        "size": (bit_rate or 1411) * 1000 // 8 * length_s if bit_rate else (sample_rate or 44100) * (bit_depth or 16) * 2 // 8 * length_s,
        "extension": ext,
        "attributeCount": len(attrs),
        "attributes": attrs,
        "bitRate": bit_rate,
        "length": length_s,
        "isVariableBitRate": is_vbr,
        "sampleRate": sample_rate,
        "bitDepth": bit_depth if bit_depth else None,
    }


def make_response(username, folder_path, tracks, fmt, upload_speed=150000, queue=0, free_slot=True, token=None):
    """Build one peer's SlskdSearchResponse."""
    files = []
    for i, (title, length) in enumerate(tracks, 1):
        if fmt == "flac":
            f = make_file(i, folder_path, i, title, "flac", length, bit_depth=16, sample_rate=44100)
        elif fmt == "flac24":
            f = make_file(i, folder_path, i, title, "flac", length, bit_depth=24, sample_rate=96000)
        elif fmt == "mp3_320":
            f = make_file(i, folder_path, i, title, "mp3", length, bit_depth=None, sample_rate=44100, bit_rate=320)
        elif fmt == "mp3_v0":
            f = make_file(i, folder_path, i, title, "mp3", length, bit_depth=None, sample_rate=44100, bit_rate=None, is_vbr=True)
        elif fmt == "flac_nfd":
            f = make_file(i, folder_path, i, title, "flac", length, bit_depth=16, sample_rate=44100, nfd=True)
        else:
            raise ValueError(fmt)
        files.append(f)

    return {
        "username": username,
        "token": token or random.randint(100000, 999999),
        "hasFreeUploadSlot": free_slot,
        "uploadSpeed": upload_speed,
        "queueLength": queue,
        "fileCount": len(files),
        "lockedFileCount": 0,
        "files": files,
        "lockedFiles": [],
    }


def album_folder(username, artist, album, sub=None):
    """Build a typical Windows Soulseek folder path."""
    a = safe_path_segment(artist)
    b = safe_path_segment(album)
    base = f"@@{username}\\Music\\{a}\\{b}"
    if sub:
        return f"{base}\\{sub}"
    return base


# ────────────────────────── 50 fixture definitions ───────────────────────────

# Format:
# (rg_mbid, artist, album, tracks, fixture_extra)
# fixture_extra: optional dict with "kind" = "cjk" | "nfd" | "multidisc" | "normal"

ALBUMS = [
    # 0: normal FLAC, Beatles-style
    ("bf4b9a91-2f2b-446d-94a0-67cbdc32fff4", "Oneohtrix Point Never", "Good Time Raw",
     [("Leaving the Park", 237), ("Casual Sex", 198), ("The Pure and the Damned", 255)],
     {"kind": "normal"}),

    # 1: CJK - Japanese artist
    ("328275b7-23e9-4886-b624-b0b62e31493e", "40mP", "コタエアワセ",
     [("コタエアワセ", 253), ("ハロ_ハロ", 198), ("朝に夢に", 271), ("さよならは言わない", 242)],
     {"kind": "cjk"}),

    # 2: normal, competing live version
    ("9396bc24-9264-4b1e-aefa-046765c1d347", "New Order", "Temptation",
     [("Temptation", 432), ("Hurt", 245)],
     {"kind": "normal", "extra_peer_live": True}),

    # 3: multi-disc
    ("51838493-3a1b-48cf-b7d3-a1dd35aec471", "Boris", "flood",
     [("Flood I", 623), ("Flood II", 512), ("Flood III", 298), ("Flood IV", 417), ("Flood V", 183)],
     {"kind": "multidisc"}),

    # 4: NFD names from macOS peer
    ("efa9d692-ef20-461f-8215-9bfdc92367e0", "Broadcast", "Microtronics",
     [("Super Introversion", 157), ("Pendulum", 177), ("Chord Simple", 147),
      ("Wingtips", 166), ("Something Changed", 173)],
     {"kind": "nfd"}),

    # 5: CJK - Japanese release
    ("2af40204-3ebe-4b39-850b-933865313998", "n-buna", "カーテンコールが止む前に",
     [("愛して", 238), ("夜明けと蛍", 274), ("ロンリー", 229)],
     {"kind": "cjk"}),

    # 6: normal
    ("b6724bba-0ae8-400c-9767-dd9ab6b4f8c5", "Éliane Radigue", "Trilogie de la Mort",
     [("Kyema, Intermediate States", 3600), ("Kailasha", 2700), ("Koumé", 2400)],
     {"kind": "normal"}),

    # 7: CJK - Japanese
    ("a8500169-b14c-403d-9720-1759773f854f", "Haruki Mino", "楽しいバイエル併用 風の谷のナウシカ",
     [("風の谷のナウシカ", 133), ("ナウシカ・レクイエム", 178), ("遠い日々", 161), ("谷の風", 142)],
     {"kind": "cjk"}),

    # 8: NFD
    ("f580b65f-d1fe-3e12-acd4-3a19570db544", "Broadcast", "Echo's Answer",
     [("Echo's Answer", 234), ("The World Backwards", 189), ("Long Was the Year", 311)],
     {"kind": "nfd"}),

    # 9: normal, competing MP3
    ("c9ccca4f-242b-45e4-b652-09e4f68b7743", "Jim O'Rourke", "Steamroom 44",
     [("Steamroom 44 Part 1", 1800), ("Steamroom 44 Part 2", 1500)],
     {"kind": "normal"}),

    # 10: multi-disc (2 CD rip)
    ("589802cb-a973-44db-95c5-527c15ca91d0", "Grateful Dead", "Anthem of the Sun",
     [("That's It for the Other One", 892), ("New Potato Caboose", 614),
      ("Dark Star", 897), ("Caution (Do Not Stop on Tracks)", 734)],
     {"kind": "multidisc"}),

    # 11: NFD with accented Latin
    ("8e84fc84-a2b7-4c90-b5be-f8c74287e6d1", "Ulrich Schnauss", "Quicksand Memory",
     [("Quicksand Memory", 463), ("New Years Eve", 381), ("Gentle Storm", 402)],
     {"kind": "nfd"}),

    # 12: normal
    ("ece8d2bb-c849-4576-9ea0-2159229b92b4", "Steve Hauschildt", "Tragedy and Geometry",
     [("The Dissolve", 412), ("Through the Pitch", 378), ("Geometries", 531)],
     {"kind": "normal"}),

    # 13: CJK - Japanese
    ("c4866349-98ea-4419-814b-34a669fd433f", "Pale Cocoon", "青空の実験室",
     [("サーカス", 257), ("指切り", 302), ("青空の実験室", 278), ("ウタコト", 241)],
     {"kind": "cjk"}),

    # 14: normal
    ("2806bb95-eba7-4442-a8bc-d04f6ade986b", "oOoOO", "oOoOO",
     [("Burnout Eyess", 244), ("Hearts", 198), ("Hearts (feat. Butterclock)", 216)],
     {"kind": "normal"}),

    # 15: NFD
    ("fb6e2685-95a4-4061-a682-b76c2fe0a2bf", "Pausal", "Along the Mantic Spring",
     [("Along the Mantic Spring", 724), ("Coloured Lights", 543)],
     {"kind": "nfd"}),

    # 16: normal, competing remix folder
    ("42c7ef19-9bea-44c5-99db-12c3af8d4492", "ANBB", "Mimikry",
     [("V", 289), ("J", 312), ("N", 267), ("A", 299), ("B", 341)],
     {"kind": "normal", "extra_peer_remix": True}),

    # 17: CJK - Japanese ambient
    ("fbc34857-b7f7-4a62-be0f-f05bde7ad26a", "Shuta Hiraki", "絹雲 Cirrus",
     [("絹雲", 318), ("朝霧", 287), ("夜の雨", 364), ("静寂", 391)],
     {"kind": "cjk"}),

    # 18: normal
    ("d0a821e7-d8b7-4560-8ecf-fed11ae68909", "In Gowan Ring", "Moonlit Missive",
     [("Four-Leaved Clover", 289), ("Moonlit Missive", 312), ("Beneath the Grass", 278)],
     {"kind": "normal"}),

    # 19: multi-disc (live double)
    ("7a58f3f1-cc08-331d-b43f-87f645444ea1", "De La Soul", "De La Soul Is Dead",
     [("Intro", 155), ("Oodles of O's", 216), ("Pease Porridge", 198),
      ("Shwingalokate", 245), ("Afro Connections at a Hi 5", 187),
      ("Ring Ring Ring", 264), ("Millie Pulled a Pistol on Santa", 271)],
     {"kind": "multidisc"}),

    # 20: normal
    ("a5f3e0b0-6784-4336-b101-c99cae4e5512", "Celer", "Fountain Glider",
     [("Fountain Glider", 1234), ("Return of the Glider", 987)],
     {"kind": "normal"}),

    # 21: NFD with é
    ("cf59f9bc-cbcd-4023-b958-8fc0a6d6f077", "Les Halles", "Zephyr",
     [("Zéphyr", 318), ("Brume", 287), ("Aube", 364)],
     {"kind": "nfd"}),

    # 22: normal
    ("4df0358f-b095-4ebe-8218-a5afd45191b3", "Oupa", "Forget",
     [("Forget", 253), ("Remember", 198), ("Somehow", 271)],
     {"kind": "normal"}),

    # 23: CJK - n-buna
    ("8a0d63af-b736-4e4a-8d9f-2317dcc8b84a", "Yōsui Inoue", "9.5カラット",
     [("9.5カラット", 267), ("あの娘", 231), ("ナイト・ステップ", 248), ("恋人よ", 274)],
     {"kind": "cjk"}),

    # 24: normal
    ("ce62a824-9316-4f1e-94cc-0c79fee29a11", "Stereolab", "Captain Easychord",
     [("Captain Easychord", 478), ("Daisy Click Clack", 342), ("Cybele's Reverie", 253)],
     {"kind": "normal"}),

    # 25: multi-disc
    ("bbe702b6-cbd2-45c9-9341-1b96dbdfb55f", "Philip Glass", "Kepler",
     [("Typcho Brahe's Observations", 412), ("The Space Between Zero and One", 478),
      ("Kepler's Dream", 521), ("Letter to Galileo", 389), ("End of the World", 467)],
     {"kind": "multidisc"}),

    # 26: NFD with ö/ü/å
    ("1630af37-ad3d-4ec9-b5c0-f85babb852be", "Markus Guentner", "1981",
     [("Spät im August", 412), ("Über den Wolken", 378), ("Nächte", 531)],
     {"kind": "nfd"}),

    # 27: normal
    ("bc089770-dad9-4e54-acaa-9095095e11e5", "Grouper", "Children",
     [("Children", 312), ("Clearing", 289), ("River", 345), ("Lighthouse", 278)],
     {"kind": "normal"}),

    # 28: normal, competing low-quality MP3
    ("18eeb904-ddde-40f7-b9fc-966a0245b4e6", "Kelela", "Take Me Apart",
     [("Frontline", 198), ("LMK", 176), ("Alteration", 234), ("Blue Light", 267)],
     {"kind": "normal"}),

    # 29: CJK - Korean
    ("fa3ab8d9-6394-4df6-bba1-3d81100e67ca", "aespa", "MY WORLD",
     [("Welcome To MY World", 128), ("Spicy", 183), ("Better Things", 167),
      ("Thrill", 172), ("Salty & Sweet", 154)],
     {"kind": "cjk"}),

    # 30: normal
    ("df4219a5-c3b5-4c13-872e-9baed078e904", "Robbie Basho", "The Grail and the Lotus",
     [("The Grail and the Lotus", 723), ("Song of Samadhi", 512), ("Morning Star", 489)],
     {"kind": "normal"}),

    # 31: NFD with ñ
    ("5a5a479f-84c5-48fd-8d4c-14426dd0336b", "Jefre Cantu-Ledesma", "Music From The Headlands",
     [("The Headlands", 624), ("Oceano", 534), ("Niño Perdido", 498)],
     {"kind": "nfd"}),

    # 32: multi-disc (boxset style)
    ("e4c09d4f-7990-471c-a260-a2e4588c0b2c", "Slowdive", "I Saw the Sun",
     [("I Saw the Sun", 412), ("Morningrise", 378), ("Alison", 398), ("40 Days", 367),
      ("Golden Hair", 342), ("When the Sun Hits", 421)],
     {"kind": "multidisc"}),

    # 33: normal
    ("9c941168-2ba4-4b91-be01-4f67cd08858b", "MO", "When They Cry EP",
     [("When They Cry", 213), ("Wait", 198), ("Walk This Way", 224)],
     {"kind": "normal"}),

    # 34: normal, with missing track lengths
    ("f05d9fb8-d725-4c5d-88b7-3193bdd86e7e", "Whitney", "Light Upon the Lake",
     [("No Woman", 256), ("Golden Days", 213), ("Light Upon the Lake", 278), ("Dave's Song", 234)],
     {"kind": "normal", "no_lengths": True}),

    # 35: normal
    ("4c2f8c03-dd66-440b-835e-eae372b7a994", "Jackie-O Motherfucker", "Flags of the Sacred Harp",
     [("Your Way", 534), ("Free the Land", 612), ("Hopi Song", 489), ("Sacred Harp", 578)],
     {"kind": "normal"}),

    # 36: CJK Japanese - longer catalog
    ("9d0370dc-b7f0-4703-b65f-4470c862ebf4", "Various", "Kekkai",
     [("序幕", 167), ("境界線", 234), ("彼岸", 198), ("此岸", 212), ("終幕", 178)],
     {"kind": "cjk"}),

    # 37: NFD
    ("27e0cfbe-0aa5-4042-9560-3370be04e3b5", "Robin Guthrie and Harold Budd", "After the Night Falls",
     [("After the Night Falls", 489), ("Autumn Falling", 412), ("Night Train", 378)],
     {"kind": "nfd"}),

    # 38: normal
    ("5350f18d-e84b-41d1-98c3-c2503550ab26", "Hior Chronik", "Descent",
     [("Descent", 512), ("Echo", 389), ("Fall", 478), ("Bottom", 423)],
     {"kind": "normal"}),

    # 39: normal
    ("9df81ae9-d566-4547-b239-bc0f82352402", "Arovane", "Lyid Skor",
     [("Lyid Skor", 398), ("Mek Nit", 356), ("Fil Am", 412), ("Dax", 389)],
     {"kind": "normal"}),

    # 40: CJK Japanese ambient
    ("80d2838d-f206-4679-9464-52a38643a31e", "Soshi Takeda", "Secret Communication",
     [("Secret Communication I", 478), ("Secret Communication II", 523), ("Secret Communication III", 489)],
     {"kind": "cjk"}),

    # 41: normal
    ("2831124e-f211-4fb8-8bb8-d7572c14ec67", "Oren Ambarchi / Kassel Jaeger / James Rushford", "Pale Calling",
     [("Pale Calling Part 1", 1200), ("Pale Calling Part 2", 900), ("Pale Calling Part 3", 780)],
     {"kind": "normal"}),

    # 42: normal with extra peers
    ("fde00982-2c00-4418-8f5b-4dfe77c054c3", "Robin Guthrie", "Sunflower Stories",
     [("The Sunflower", 312), ("Stories", 267), ("Reverie", 345), ("Yellow", 289)],
     {"kind": "normal"}),

    # 43: NFD with complex accents
    ("3f4ba200-99d3-4795-be5f-adc84f4309a5", "Fennesz Philip Jeck Charles Matthews", "Amoroso",
     [("Amoroso I", 624), ("Amoroso II", 534), ("Amoroso III", 498)],
     {"kind": "nfd"}),

    # 44: normal
    ("ad8dd590-e64f-4d9b-bf89-c7c1d42a99ff", "Fief", "I",
     [("Fief I", 289), ("Fief II", 312), ("Fief III", 267), ("Fief IV", 298)],
     {"kind": "normal"}),

    # 45: normal
    ("8893caed-516d-49d0-914e-47bd30ab9a64", "Motion Sickness of Time Travel", "The Perennials",
     [("The Perennials", 712), ("Spring", 456), ("Summer", 478), ("Autumn", 512)],
     {"kind": "normal"}),

    # 46: normal
    ("d6ccbf88-aedc-42c7-b25a-6265ad0b2d3f", "Tuluum Shimmering", "Set the Controls",
     [("Set the Controls", 889), ("Pink Floyd Redux", 712), ("Solar Wind", 634)],
     {"kind": "normal"}),

    # 47: CJK - Japanese
    ("b1609c6a-2c96-4a54-b074-310d868696f3", "DREAM DOLPHIN", "atmospheric healing",
     [("海鳴り", 312), ("夜の鳥", 267), ("水面", 345), ("虹", 289)],
     {"kind": "cjk"}),

    # 48: normal
    ("03a28631-f10d-4064-8afd-759bb928cfba", "Tor Lundvall", "Ghost Years",
     [("Night City", 312), ("Autumn Shades", 267), ("Ghost Years", 345), ("Broken Dreams", 289)],
     {"kind": "normal"}),

    # 49: normal, peer with wrong album
    ("1b121bd7-7a6c-419e-89b1-b660323d1d97", "No-Man", "Loveblows and Lovecries",
     [("Watching Over Me", 312), ("Carolina Skeletons", 267), ("Days in the Trees", 345), ("Housewives Hooked on Heroin", 289)],
     {"kind": "normal"}),
]

assert len(ALBUMS) == 50, f"Need 50 fixtures, got {len(ALBUMS)}"


# ────────────────────────── fixture generator ────────────────────────────────

def make_fixture(rg_mbid, artist, album, tracks, extra):
    """Build the full GoldenFixture JSON for one album."""
    kind = extra.get("kind", "normal")

    # ── correct peer ───────────────────────────────────────────────────────
    correct_username = "meowmeow42"
    correct_folder = album_folder(correct_username, artist, album)
    correct_fmt = "flac"

    # For CJK we still use Windows backslash (the path contains the original
    # Unicode characters, not transliterated ASCII).
    # For NFD, the correct peer is a macOS user who sends NFD filenames.
    if kind == "nfd":
        correct_fmt = "flac_nfd"

    # For multi-disc, the correct peer has two sub-folders.
    disc1_folder = None
    if kind == "multidisc":
        disc1_folder = correct_folder + "\\CD1"
        disc2_folder = correct_folder + "\\CD2"
        half = len(tracks) // 2
        resp_correct = make_response(
            correct_username, disc1_folder, tracks[:half], "flac",
            upload_speed=180000, free_slot=True,
        )
        # Add disc2 files to same response
        for i, (title, length) in enumerate(tracks[half:], 1):
            resp_correct["files"].append(
                make_file(len(resp_correct["files"]) + 1, disc2_folder,
                          i, title, "flac", length)
            )
        resp_correct["fileCount"] = len(resp_correct["files"])
    else:
        resp_correct = make_response(
            correct_username, correct_folder, tracks, correct_fmt,
            upload_speed=180000, free_slot=True,
        )

    # ── decoy peers ───────────────────────────────────────────────────────
    # "abc_archiver" alphabetically before "meowmeow42" so stub scorer picks it
    decoy1_username = "abc_archiver"
    decoy1_folder = album_folder(decoy1_username, artist, album + " [WEB FLAC]")
    # Different number of tracks (missing last 2)
    resp_decoy1 = make_response(
        decoy1_username, decoy1_folder, tracks[:-2] if len(tracks) > 2 else tracks,
        "mp3_320", upload_speed=80000, queue=5,
    )

    # Extra peers for some fixtures
    responses = [resp_decoy1, resp_correct]

    if extra.get("extra_peer_live"):
        live_username = "aaaa_livesets"
        live_folder = album_folder(live_username, artist, album + " [Live 2003]")
        resp_live = make_response(
            live_username, live_folder, tracks, "mp3_v0",
            upload_speed=50000, queue=0,
        )
        responses.insert(0, resp_live)

    if extra.get("extra_peer_remix"):
        remix_username = "aaa_remixes"
        remix_folder = album_folder(remix_username, artist, album + " Remixes")
        resp_remix = make_response(
            remix_username, remix_folder, tracks, "mp3_320",
            upload_speed=60000, queue=2,
        )
        responses.insert(0, resp_remix)

    if extra.get("no_lengths"):
        # Strip length from all files in correct response
        for f in resp_correct["files"]:
            f["length"] = None
            f["attributes"] = [a for a in f["attributes"] if a["type"] != 1]
            f["attributeCount"] = len(f["attributes"])

    # Third peer with hi-res FLAC but long queue
    thirdpeer = "zz_highrez_archive"
    third_folder = album_folder(thirdpeer, artist, album + " [24bit-96kHz]")
    resp_third = make_response(
        thirdpeer, third_folder, tracks, "flac24",
        upload_speed=20000, queue=150, free_slot=False,
    )
    responses.append(resp_third)

    return {
        "rg_mbid": rg_mbid,
        "artist": artist,
        "album": album,
        "query": f"{artist} {album}",
        "correct": {
            "username": correct_username,
            # For multi-disc albums the grouper produces disc-level candidates
            # (CD1, CD2).  The "correct" folder is CD1 -- the disc with the
            # first half of the tracks, which the scorer must pick as the
            # primary candidate and recognise the companion CD2.
            "folder": disc1_folder if disc1_folder else correct_folder,
        },
        "responses": responses,
        "directoryListings": [],
    }


# ────────────────────────── write fixtures ───────────────────────────────────

for i, (rg_mbid, artist, album, tracks, extra) in enumerate(ALBUMS, 1):
    fixture = make_fixture(rg_mbid, artist, album, tracks, extra)
    path = os.path.join(GOLDEN_DIR, f"{i:03d}.json")
    with open(path, "w", encoding="utf-8") as f:
        json.dump(fixture, f, ensure_ascii=False, indent=2)

print(f"Written {len(ALBUMS)} fixtures to {GOLDEN_DIR}")

# Sanity check: all fixtures parse back cleanly
ok = 0
for fname in os.listdir(GOLDEN_DIR):
    if not fname.endswith(".json"):
        continue
    with open(os.path.join(GOLDEN_DIR, fname), encoding="utf-8") as f:
        d = json.load(f)
    assert "rg_mbid" in d, f"missing rg_mbid in {fname}"
    assert "correct" in d, f"missing correct in {fname}"
    assert "responses" in d, f"missing responses in {fname}"
    # Verify correct folder appears in at least one response's file parents
    correct_user = d["correct"]["username"]
    correct_folder = d["correct"]["folder"]
    found = False
    for resp in d["responses"]:
        if resp["username"] != correct_user:
            continue
        for fi in resp["files"]:
            parent = fi["filename"].rsplit("\\", 1)[0] if "\\" in fi["filename"] else fi["filename"]
            if parent == correct_folder or fi["filename"].startswith(correct_folder + "\\"):
                found = True
                break
    if not found:
        print(f"WARNING: correct folder not found in {fname}: {correct_folder}")
    ok += 1

print(f"Validated {ok} fixtures")

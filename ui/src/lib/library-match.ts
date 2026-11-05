import type { LibraryArtist } from '@/api'

/** A library artist that can be opened: beets rows tagged without an MBID have no artist page. */
export type OpenableArtist = LibraryArtist & { mbid: string }

function fold(s: string): string {
  return s.toLowerCase().normalize('NFKD').replace(/\p{M}/gu, '')
}

/**
 * Library artists matching `term`, best first: name starts with it, then a
 * word in the name does, then it appears anywhere in the name or sort name.
 * Matched in the browser so a slow link costs nothing per keystroke.
 */
export function matchLibraryArtists(artists: readonly LibraryArtist[], term: string, limit: number): OpenableArtist[] {
  const t = fold(term.trim())
  if (t.length < 2) return []
  const ranked: { a: OpenableArtist; rank: number }[] = []
  for (const a of artists) {
    if (!a.mbid) continue
    const name = fold(a.name)
    const at = name.indexOf(t)
    let rank: number
    if (at === 0) rank = 0
    else if (at > 0 && /[\s\p{P}]/u.test(name[at - 1])) rank = 1
    else if (at > 0 || (a.sort_name && fold(a.sort_name).includes(t))) rank = 2
    else continue
    ranked.push({ a: a as OpenableArtist, rank })
  }
  // Array#sort is stable, so equal ranks keep the library's name order.
  ranked.sort((x, y) => x.rank - y.rank || y.a.album_count - x.a.album_count)
  return ranked.slice(0, limit).map((r) => r.a)
}

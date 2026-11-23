import type { Track } from '@/api'
import { formatDuration } from '@/lib/format'

/** Tracks grouped by medium; disc headings only when there is more than one. */
export function Tracklist({ tracks, albumArtist }: { tracks: Track[]; albumArtist: string }) {
  if (tracks.length === 0) {
    return (
      <p className="rounded-lg border border-dashed px-4 py-8 text-center text-sm text-muted-foreground">
        MusicBrainz has no tracks for this release.
      </p>
    )
  }
  const media = new Map<number, Track[]>()
  for (const t of tracks) media.set(t.medium, [...(media.get(t.medium) ?? []), t])
  const multi = media.size > 1

  return (
    <div className="overflow-hidden rounded-lg border bg-card">
      {[...media.entries()].map(([n, list]) => {
        const length = list.reduce((s, t) => s + (t.length_ms ?? 0), 0)
        return (
          <div key={n}>
            {(multi || list[0].medium_title) && (
              <div className="flex items-baseline justify-between border-b bg-muted/50 px-4 py-1.5 text-xs font-medium text-muted-foreground">
                <span>
                  {list[0].medium_format || 'Disc'} {n}
                  {list[0].medium_title && <span className="font-normal">: {list[0].medium_title}</span>}
                </span>
                <span className="tabular-nums">{formatDuration(length)}</span>
              </div>
            )}
            <ol>
              {list.map((t) => (
                <li
                  key={`${t.medium}-${t.position}`}
                  className="flex items-baseline gap-3 border-b px-4 py-1.5 text-sm last:border-b-0"
                >
                  <span className="w-7 shrink-0 text-right text-xs text-muted-foreground tabular-nums">{t.number}</span>
                  <span className="min-w-0 flex-1">
                    {t.title}
                    {t.artist_credit && t.artist_credit !== albumArtist && (
                      <span className="text-muted-foreground"> by {t.artist_credit}</span>
                    )}
                  </span>
                  <span className="shrink-0 text-muted-foreground tabular-nums">{formatDuration(t.length_ms)}</span>
                </li>
              ))}
            </ol>
          </div>
        )
      })}
    </div>
  )
}

import type { LibraryCopy } from '@/api'
import { formatBitrate } from '@/lib/format'

function quality(c: LibraryCopy) {
  const parts = [c.formats.join('/') || null, formatBitrate(c.min_bitrate, c.max_bitrate) || null]
  if (c.max_samplerate) {
    const khz = c.max_samplerate / 1000
    parts.push(`${Number.isInteger(khz) ? khz : khz.toFixed(1)} kHz${c.max_bitdepth ? ` / ${c.max_bitdepth}-bit` : ''}`)
  }
  return parts.filter(Boolean).join(', ')
}

/** The beets albums matching this group, as beets stores them now. */
export function LibraryCopies({ copies }: { copies: LibraryCopy[] }) {
  return (
    <ul className="flex flex-col gap-2">
      {copies.map((c) => (
        <li key={c.beets_id} className="rounded-lg border bg-card px-4 py-3 text-sm">
          <div className="flex flex-wrap items-baseline justify-between gap-x-3">
            <span className="font-medium">{c.album}</span>
            <span className="text-muted-foreground tabular-nums">{c.track_count} tracks</span>
          </div>
          <div className="mt-0.5 text-muted-foreground">{quality(c)}</div>
          {c.path && (
            <div className="mt-1.5 font-mono [overflow-wrap:anywhere] text-xs text-muted-foreground/80">{c.path}</div>
          )}
        </li>
      ))}
    </ul>
  )
}

import { Link } from '@tanstack/react-router'
import type { ArtistPage, ArtistReleaseGroup } from '@/api'
import { cn } from '@/lib/utils'
import { byYear, statusOf } from './groups'

const CELL: Record<ReturnType<typeof statusOf>, string> = {
  owned: 'bg-state-owned',
  wanted: 'bg-state-wanted/70',
  paused: 'bg-state-paused/50',
  missing: 'bg-transparent border border-dashed border-muted-foreground/45',
}

function Legend({ className, label, n }: { className: string; label: string; n: number }) {
  return (
    <span className="flex items-center gap-1.5">
      <span aria-hidden="true" className={cn('size-2.5 rounded-[2px]', className)} />
      <span className="tabular-nums">{n}</span> {label}
    </span>
  )
}

/** What the meter reads from an artist or label page. */
export interface MeterPage {
  completeness: ArtistPage['completeness']
  release_groups: ArtistReleaseGroup[]
  watch?: unknown
  truncated: boolean
  total_release_groups: number
}

/**
 * The discography as a strip of cells, one per release group the watch's
 * filter covers, oldest left. A gap in the owned run is the missing album,
 * visible before reading a single row; each cell opens that album.
 *
 * `subject` words the truncation note: an artist page keeps the oldest
 * groups, a label page the newest.
 */
export function CompletenessMeter({ page, subject = 'artist' }: { page: MeterPage; subject?: 'artist' | 'label' }) {
  const { filtered, all } = page.completeness
  const groups = page.release_groups.filter((g) => g.in_filter).sort(byYear)
  const missing = filtered.total - filtered.owned - filtered.wanted - filtered.paused
  // A strip of one cell per group stops fitting at about 150 (Bach has 1,590
  // albums); past that the cells become a wrapping grid of fixed squares.
  const dense = groups.length > 150
  const pct = filtered.total ? Math.round((filtered.owned / filtered.total) * 100) : 0

  return (
    <div className="rounded-xl border bg-card p-5">
      <div className="flex flex-wrap items-baseline justify-between gap-x-6 gap-y-1">
        <p className="font-heading text-4xl font-semibold tracking-tight tabular-nums">
          {filtered.owned}
          <span className="text-2xl text-muted-foreground"> / {filtered.total}</span>
        </p>
        <p className="text-sm text-muted-foreground">
          {page.watch ? 'of the types you monitor' : 'of albums and EPs, the default for monitoring'}, {pct}% owned
        </p>
      </div>
      {page.truncated && (
        <p className="mt-2 text-sm text-muted-foreground">
          MusicBrainz lists {page.total_release_groups.toLocaleString()} release groups for this {subject}; these counts
          cover the {subject === 'artist' ? 'oldest' : 'newest'} {page.release_groups.length.toLocaleString()}.
        </p>
      )}
      {groups.length > 0 ? (
        <div
          className={cn('mt-4 flex gap-[3px]', dense ? 'max-h-40 flex-wrap overflow-y-auto' : 'h-7')}
          role="img"
          aria-label={`${filtered.owned} owned, ${filtered.wanted} wanted, ${filtered.paused} unmonitored, ${missing} missing`}
        >
          {groups.map((g) => (
            <Link
              key={g.mbid}
              to="/album/$rgMbid"
              params={{ rgMbid: g.mbid }}
              title={`${g.first_year ?? 'Undated'}: ${g.title} (${statusOf(g)})`}
              className={cn(
                dense ? 'size-2.5 flex-none' : 'min-w-[3px] max-w-6 flex-1',
                'rounded-[2px] transition-transform hover:-translate-y-0.5 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none',
                CELL[statusOf(g)],
              )}
            />
          ))}
        </div>
      ) : (
        <p className="mt-4 text-sm text-muted-foreground">No release groups match the monitored types.</p>
      )}
      <div className="mt-3 flex flex-wrap gap-x-5 gap-y-1 text-xs text-muted-foreground">
        <Legend className={CELL.owned} label="owned" n={filtered.owned} />
        <Legend className={CELL.wanted} label="wanted" n={filtered.wanted} />
        <Legend className={CELL.paused} label="unmonitored" n={filtered.paused} />
        <Legend className={CELL.missing} label="missing" n={missing} />
        <span className="ml-auto tabular-nums">
          Every release type: {all.owned} of {all.total} owned, {all.wanted} wanted
        </span>
      </div>
    </div>
  )
}

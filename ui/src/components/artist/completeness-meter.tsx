import { Link } from '@tanstack/react-router'
import type { ArtistPage } from '@/api'
import { cn } from '@/lib/utils'
import { byYear, statusOf } from './groups'

const CELL: Record<ReturnType<typeof statusOf>, string> = {
  owned: 'bg-state-owned',
  wanted: 'bg-state-wanted/70',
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

/**
 * The discography as a strip of cells, one per release group the artist's
 * filter covers, oldest left. A gap in the owned run is the missing album,
 * visible before reading a single row; each cell opens that album.
 */
export function CompletenessMeter({ page }: { page: ArtistPage }) {
  const { filtered, all } = page.completeness
  const groups = page.release_groups.filter((g) => g.in_filter).sort(byYear)
  const missing = filtered.total - filtered.owned - filtered.wanted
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
      {groups.length > 0 ? (
        <div className="mt-4 flex h-7 gap-[3px]" role="img" aria-label={`${filtered.owned} owned, ${filtered.wanted} wanted, ${missing} missing`}>
          {groups.map((g) => (
            <Link
              key={g.mbid}
              to="/album/$rgMbid"
              params={{ rgMbid: g.mbid }}
              title={`${g.first_year ?? 'Undated'}: ${g.title} (${statusOf(g)})`}
              className={cn(
                'min-w-[3px] max-w-6 flex-1 rounded-[2px] transition-transform hover:-translate-y-0.5 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none',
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
        <Legend className={CELL.missing} label="missing" n={missing} />
        <span className="ml-auto tabular-nums">
          Every release type: {all.owned} of {all.total} owned, {all.wanted} wanted
        </span>
      </div>
    </div>
  )
}

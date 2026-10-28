import { Link, useNavigate } from '@tanstack/react-router'
import { CheckIcon } from 'lucide-react'
import type { AlbumRelease } from '@/api'
import { TableFrame } from '@/components/data-table-frame'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { cn } from '@/lib/utils'

function labelText(r: AlbumRelease) {
  return r.labels
    .map((l) => [l.name, l.catalog_number].filter(Boolean).join(' '))
    .filter(Boolean)
    .join('; ')
}

/**
 * Label names link to the label page. The row itself selects the release,
 * so a label click stops there.
 */
function ReleaseLabels({ release }: { release: AlbumRelease }) {
  return release.labels.map((l, i) => (
    <span key={i}>
      {i > 0 && '; '}
      {l.mbid && l.name ? (
        <Link
          to="/label/$mbid"
          params={{ mbid: l.mbid }}
          className="hover:text-primary hover:underline underline-offset-4"
          onClick={(e) => e.stopPropagation()}
        >
          {l.name}
        </Link>
      ) : (
        l.name
      )}
      {l.catalog_number && ` ${l.catalog_number}`}
    </span>
  ))
}

/** Every release of the group; choosing one shows its tracklist. */
export function ReleasesTable({
  rgMbid,
  releases,
  selected,
}: {
  rgMbid: string
  releases: AlbumRelease[]
  selected?: string | null
}) {
  const navigate = useNavigate()
  const choose = (mbid: string) =>
    void navigate({
      to: '/album/$rgMbid',
      params: { rgMbid },
      search: { release: mbid },
      replace: true,
      resetScroll: false,
    })

  return (
    <TableFrame>
      <Table className="table-fixed">
        <TableHeader>
          <TableRow>
            <TableHead className="w-28">Date</TableHead>
            <TableHead className="w-16">Country</TableHead>
            <TableHead className="w-32">Format</TableHead>
            <TableHead>Label and catalog no.</TableHead>
            <TableHead className="w-16 text-right">Tracks</TableHead>
            <TableHead className="w-24">Library</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {releases.map((r) => {
            const active = r.mbid === selected
            return (
              <TableRow
                key={r.mbid}
                data-state={active ? 'selected' : undefined}
                aria-selected={active}
                tabIndex={0}
                className={cn('cursor-pointer', active && 'shadow-[inset_2px_0_0_var(--primary)]')}
                onClick={() => choose(r.mbid)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault()
                    choose(r.mbid)
                  }
                }}
              >
                <TableCell className="tabular-nums">
                  {r.date ?? <span className="text-muted-foreground">Undated</span>}
                  {r.status && r.status !== 'Official' && (
                    <div className="text-xs text-muted-foreground">{r.status}</div>
                  )}
                </TableCell>
                <TableCell className="text-muted-foreground">{r.country ?? ''}</TableCell>
                <TableCell className="truncate" title={r.formats.join(', ')}>{r.format ?? ''}</TableCell>
                <TableCell className="truncate text-muted-foreground" title={labelText(r)}>
                  {r.title && <span className="sr-only">{r.title}: </span>}
                  <ReleaseLabels release={r} />
                </TableCell>
                <TableCell className="text-right tabular-nums">{r.track_count ?? ''}</TableCell>
                <TableCell>
                  {r.in_library && (
                    <span className="flex items-center gap-1 text-state-owned">
                      <CheckIcon className="size-3.5" />
                      In library
                    </span>
                  )}
                </TableCell>
              </TableRow>
            )
          })}
        </TableBody>
      </Table>
    </TableFrame>
  )
}

import { Link } from '@tanstack/react-router'
import type { ArtistReleaseGroup } from '@/api'
import { AlbumMonitorToggle } from '@/components/album-monitor-toggle'
import { AlbumStatus } from '@/components/album-status'
import { TableFrame } from '@/components/data-table-frame'
import { SortHead } from '@/components/sort-head'
import { Badge } from '@/components/ui/badge'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { type SortAccessors, useSorted } from '@/lib/use-sort'
import { cn } from '@/lib/utils'
import { BUCKET_TITLE, type TypeBucket } from './groups'

type GroupSortKey = 'year' | 'title' | 'status'
const SORT: SortAccessors<ArtistReleaseGroup, GroupSortKey> = {
  year: (g) => g.first_year,
  title: (g) => g.title,
  status: (g) => statusRank(g),
}

/** Owned, then tracked, then missing. */
const statusRank = (g: { owned: boolean; wanted?: unknown }) => (g.owned ? 0 : g.wanted ? 1 : 2)

/** One primary-type section of the discography. */
export function ReleaseGroupTable({ bucket, groups }: { bucket: TypeBucket; groups: ArtistReleaseGroup[] }) {
  const { sort, rows } = useSorted(groups, SORT)
  const owned = groups.filter((g) => g.owned).length
  return (
    <section>
      <div className="mb-2 flex items-baseline gap-3">
        <h2 className="font-heading text-lg font-semibold">{BUCKET_TITLE[bucket]}</h2>
        <span className="text-sm text-muted-foreground tabular-nums">
          {owned} of {groups.length} owned
        </span>
      </div>
      <TableFrame>
        <Table className="table-fixed">
          <TableHeader>
            <TableRow>
              <SortHead label="Year" sortKey="year" sort={sort} className="w-16" />
              <SortHead label="Title" sortKey="title" sort={sort} />
              <SortHead label="Status" sortKey="status" sort={sort} className="w-32" />
              <TableHead className="w-24 text-right">Monitor</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows?.map((g) => (
              <TableRow key={g.mbid} className={cn(!g.in_filter && !g.owned && !g.wanted && 'text-muted-foreground')}>
                <TableCell className="tabular-nums text-muted-foreground">{g.first_year ?? '—'}</TableCell>
                <TableCell className="truncate">
                  <Link
                    to="/album/$rgMbid"
                    params={{ rgMbid: g.mbid }}
                    className="font-medium hover:text-primary hover:underline underline-offset-4"
                    title={g.title}
                  >
                    {g.title}
                  </Link>
                  {bucket === 'Other' && g.primary_type && (
                    <Badge variant="secondary" className="ml-2 align-middle">
                      {g.primary_type}
                    </Badge>
                  )}
                  {g.secondary_types.map((t) => (
                    <Badge key={t} variant="outline" className="ml-2 align-middle text-muted-foreground">
                      {t}
                    </Badge>
                  ))}
                </TableCell>
                <TableCell>
                  <AlbumStatus owned={g.owned} wanted={g.wanted} />
                </TableCell>
                <TableCell className="text-right">
                  <AlbumMonitorToggle rgMbid={g.mbid} title={g.title} owned={g.owned} wanted={g.wanted} />
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </TableFrame>
    </section>
  )
}

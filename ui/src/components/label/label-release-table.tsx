import { Link } from '@tanstack/react-router'
import type { LabelReleaseGroup } from '@/api'
import { AlbumMonitorToggle } from '@/components/album-monitor-toggle'
import { AlbumStatus } from '@/components/album-status'
import { TableFrame } from '@/components/data-table-frame'
import { SortHead } from '@/components/sort-head'
import { Badge } from '@/components/ui/badge'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import type { SortState } from '@/lib/use-sort'
import { cn } from '@/lib/utils'
import type { LabelSortKey } from './sort'

const LINK = 'hover:text-primary hover:underline underline-offset-4'

/**
 * One page of a label's catalogue, with artist and type. The caller sorts
 * the whole list before paging, so `sort` only drives the headers here.
 */
export function LabelReleaseTable({ groups, sort }: { groups: LabelReleaseGroup[]; sort: SortState<LabelSortKey> }) {
  return (
    <TableFrame>
      <Table className="table-fixed">
        <TableHeader>
          <TableRow>
            <SortHead label="Year" sortKey="year" sort={sort} className="w-16" />
            <SortHead label="Title" sortKey="title" sort={sort} />
            <SortHead label="Artist" sortKey="artist" sort={sort} className="w-[28%]" />
            <SortHead label="Type" sortKey="type" sort={sort} className="w-24" />
            <SortHead label="Status" sortKey="status" sort={sort} className="w-32" />
            <TableHead className="w-24 text-right">Monitor</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {groups.map((g) => (
            <TableRow key={g.mbid} className={cn(!g.in_filter && !g.owned && !g.wanted && 'text-muted-foreground')}>
              <TableCell className="tabular-nums text-muted-foreground">{g.first_year ?? '—'}</TableCell>
              <TableCell className="truncate">
                <Link
                  to="/album/$rgMbid"
                  params={{ rgMbid: g.mbid }}
                  className={cn('font-medium', LINK)}
                  title={g.title}
                >
                  {g.title}
                </Link>
                {g.secondary_types.map((t) => (
                  <Badge key={t} variant="outline" className="ml-2 align-middle text-muted-foreground">
                    {t}
                  </Badge>
                ))}
              </TableCell>
              <TableCell className="truncate" title={g.artist}>
                {g.artist_mbid ? (
                  <Link to="/artist/$mbid" params={{ mbid: g.artist_mbid }} className={LINK}>
                    {g.artist}
                  </Link>
                ) : (
                  g.artist
                )}
              </TableCell>
              <TableCell className="text-muted-foreground">{g.primary_type ?? '—'}</TableCell>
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
  )
}

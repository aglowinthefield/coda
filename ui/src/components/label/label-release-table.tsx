import { Link } from '@tanstack/react-router'
import type { LabelReleaseGroup } from '@/api'
import { AlbumMonitorToggle } from '@/components/album-monitor-toggle'
import { AlbumStatus } from '@/components/album-status'
import { TableFrame } from '@/components/data-table-frame'
import { Badge } from '@/components/ui/badge'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { cn } from '@/lib/utils'

const LINK = 'hover:text-primary hover:underline underline-offset-4'

/** One page of a label's catalogue, newest first, with artist and type. */
export function LabelReleaseTable({ groups }: { groups: LabelReleaseGroup[] }) {
  return (
    <TableFrame>
      <Table className="table-fixed">
        <TableHeader>
          <TableRow>
            <TableHead className="w-16">Year</TableHead>
            <TableHead>Title</TableHead>
            <TableHead className="w-[28%]">Artist</TableHead>
            <TableHead className="w-24">Type</TableHead>
            <TableHead className="w-32">Status</TableHead>
            <TableHead className="w-24 text-right">Monitor</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {groups.map((g) => (
            <TableRow key={g.mbid} className={cn(!g.in_filter && !g.owned && !g.wanted && 'text-muted-foreground')}>
              <TableCell className="tabular-nums text-muted-foreground">{g.first_year ?? '—'}</TableCell>
              <TableCell className="truncate">
                <Link to="/album/$rgMbid" params={{ rgMbid: g.mbid }} className={cn('font-medium', LINK)} title={g.title}>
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

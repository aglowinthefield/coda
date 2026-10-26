import { Link } from '@tanstack/react-router'
import type { ArtistReleaseGroup } from '@/api'
import { AlbumMonitorToggle } from '@/components/album-monitor-toggle'
import { AlbumStatus } from '@/components/album-status'
import { TableFrame } from '@/components/data-table-frame'
import { Badge } from '@/components/ui/badge'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { cn } from '@/lib/utils'
import { BUCKET_TITLE, type TypeBucket } from './groups'

/** One primary-type section of the discography. */
export function ReleaseGroupTable({ bucket, groups }: { bucket: TypeBucket; groups: ArtistReleaseGroup[] }) {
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
              <TableHead className="w-16">Year</TableHead>
              <TableHead>Title</TableHead>
              <TableHead className="w-32">Status</TableHead>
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
                    className="font-medium hover:text-primary hover:underline underline-offset-4"
                    title={g.title}
                  >
                    {g.title}
                  </Link>
                  {bucket === 'Other' && g.primary_type && (
                    <Badge variant="secondary" className="ml-2 align-middle">{g.primary_type}</Badge>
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

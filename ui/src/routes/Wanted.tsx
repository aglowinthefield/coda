import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { api, type WantedState } from '@/api'
import { MessageRow, SkeletonRows, TableFrame } from '@/components/data-table-frame'
import { PageHeader } from '@/components/page-header'
import { StatusBadge, StatusDot } from '@/components/status-badge'
import { WANTED_STATE_LABEL, WANTED_STATES } from '@/lib/wanted-state'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'

const COLUMNS = 6

export function Wanted() {
  const [state, setState] = useState<WantedState>('wanted')
  const wanted = useQuery({
    queryKey: ['wanted', state],
    queryFn: () => api.wanted(state),
  })

  return (
    <section className="mx-auto max-w-6xl">
      <PageHeader
        title="Wanted"
        description="Release groups coda is tracking, by state. Titles and artists come from MusicBrainz each time this list loads."
      />
      <Tabs value={state} onValueChange={(v) => setState(v as WantedState)} className="mb-4">
        <div className="overflow-x-auto">
          <TabsList aria-label="State">
            {WANTED_STATES.map((option) => (
              <TabsTrigger key={option} value={option} className="px-2.5">
                <StatusDot state={option} />
                {WANTED_STATE_LABEL[option]}
              </TabsTrigger>
            ))}
          </TabsList>
        </div>
      </Tabs>
      <TableFrame>
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Release group</TableHead>
              <TableHead className="w-20 text-right">Year</TableHead>
              <TableHead className="w-28">Type</TableHead>
              <TableHead className="w-32">State</TableHead>
              <TableHead className="w-28">Added</TableHead>
              <TableHead className="w-24">Source</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {wanted.isPending && <SkeletonRows columns={COLUMNS} />}
            {wanted.isError && (
              <MessageRow columns={COLUMNS}>
                <span role="alert" className="text-destructive">
                  {wanted.error.message}
                </span>
              </MessageRow>
            )}
            {wanted.data?.length === 0 && (
              <MessageRow columns={COLUMNS}>No releases in this state.</MessageRow>
            )}
            {wanted.data?.map((item) => (
              <TableRow key={item.id}>
                <TableCell className="max-w-0 whitespace-normal">
                  <Link
                    to="/album/$rgMbid"
                    params={{ rgMbid: item.rg_mbid }}
                    className="block truncate font-medium hover:text-primary hover:underline underline-offset-4"
                    title={item.title ?? item.rg_mbid}
                  >
                    {item.title ?? item.rg_mbid}
                  </Link>
                  {item.artist && <div className="truncate text-muted-foreground">{item.artist}</div>}
                </TableCell>
                <TableCell className="text-right text-muted-foreground">{item.first_year ?? ''}</TableCell>
                <TableCell className="text-muted-foreground">{item.primary_type ?? 'Unknown'}</TableCell>
                <TableCell>
                  <StatusBadge state={item.state} />
                </TableCell>
                <TableCell className="text-muted-foreground">{new Date(item.added_at).toLocaleDateString()}</TableCell>
                <TableCell className="text-muted-foreground capitalize">{item.source}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </TableFrame>
    </section>
  )
}

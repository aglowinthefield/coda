import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { api, type WantedItem, type WantedState } from '@/api'
import { MessageRow, SkeletonRows, TableFrame } from '@/components/data-table-frame'
import { PageHeader } from '@/components/page-header'
import { SortHead } from '@/components/sort-head'
import { StatusBadge, StatusDot } from '@/components/status-badge'
import { WANTED_STATE_LABEL, WANTED_STATES } from '@/lib/wanted-state'
import { Table, TableBody, TableCell, TableHeader, TableRow } from '@/components/ui/table'
import { type SortAccessors, useSorted } from '@/lib/use-sort'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'

const COLUMNS = 6

type WantedSortKey = 'title' | 'year' | 'type' | 'state' | 'added' | 'source'
const SORT: SortAccessors<WantedItem, WantedSortKey> = {
  title: (w) => w.title ?? w.rg_mbid,
  year: (w) => w.first_year,
  type: (w) => w.primary_type ?? 'Unknown',
  state: (w) => w.state,
  added: (w) => w.added_at,
  source: (w) => w.source,
}

export function Wanted() {
  const [state, setState] = useState<WantedState>('wanted')
  const wanted = useQuery({
    queryKey: ['wanted', state],
    queryFn: () => api.wanted(state),
  })

  const { sort, rows } = useSorted(wanted.data, SORT)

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
              <SortHead label="Release group" sortKey="title" sort={sort} />
              <SortHead label="Year" sortKey="year" sort={sort} className="w-20 text-right" />
              <SortHead label="Type" sortKey="type" sort={sort} className="w-28" />
              <SortHead label="State" sortKey="state" sort={sort} className="w-32" />
              <SortHead label="Added" sortKey="added" sort={sort} className="w-28" />
              <SortHead label="Source" sortKey="source" sort={sort} className="w-24" />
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
            {rows?.map((item) => (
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

import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { api, type WantedItem, type WantedState } from '@/api'
import { MessageRow, SkeletonRows, TableFrame } from '@/components/data-table-frame'
import { PageHeader } from '@/components/page-header'
import { Pager } from '@/components/pager'
import { SortHead } from '@/components/sort-head'
import { StatusBadge, StatusDot } from '@/components/status-badge'
import { WANTED_STATE_LABEL, WANTED_STATES } from '@/lib/wanted-state'
import { Table, TableBody, TableCell, TableHeader, TableRow } from '@/components/ui/table'
import { type SortAccessors, useSorted } from '@/lib/use-sort'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'

const COLUMNS = 6
/** The wanted state holds about 2,900 rows; the whole state loads, 100 render at a time. */
const PAGE_SIZE = 100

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
  const [page, setPage] = useState(1)
  const wanted = useQuery({
    queryKey: ['wanted', state],
    queryFn: () => api.wanted(state),
  })

  // Sorted before paging, so a header orders the whole state, not one page.
  const { sort: sortState, rows: sorted = [] } = useSorted(wanted.data, SORT)
  // A new order starts again at page 1; staying on page 7 would show arbitrary rows.
  const sort = {
    ...sortState,
    toggle: (key: WantedSortKey) => {
      sortState.toggle(key)
      setPage(1)
    },
  }
  const pages = Math.max(1, Math.ceil(sorted.length / PAGE_SIZE))
  const current = Math.min(page, pages)
  const rows = sorted.slice((current - 1) * PAGE_SIZE, current * PAGE_SIZE)

  return (
    <section className="mx-auto max-w-6xl">
      <PageHeader
        title="Wanted"
        description="Release groups coda is tracking, by state. Titles and artists come from MusicBrainz each time this list loads."
      />
      <Tabs
        value={state}
        onValueChange={(v) => {
          setState(v as WantedState)
          setPage(1)
        }}
        className="mb-4"
      >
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
            {rows.map((item) => (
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
      <div className="mt-4 flex items-center justify-between gap-2 text-sm text-muted-foreground tabular-nums">
        <span>{wanted.data && `${sorted.length.toLocaleString()} release groups`}</span>
        <Pager page={current} pages={pages} onPage={setPage} className="" />
      </div>
    </section>
  )
}

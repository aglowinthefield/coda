import { useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link, useParams } from '@tanstack/react-router'
import { ChevronLeftIcon, ChevronRightIcon, SearchIcon } from 'lucide-react'
import { api } from '@/api'
import { useSorted } from '@/lib/use-sort'
import { CompletenessMeter } from '@/components/artist/completeness-meter'
import { BUCKET_TITLE, TYPE_BUCKETS, bucketOf, type TypeBucket } from '@/components/artist/groups'
import { LabelReleaseTable } from '@/components/label/label-release-table'
import { LABEL_SORT } from '@/components/label/sort'
import { LibraryUnavailable } from '@/components/library-unavailable'
import { MonitorWatch } from '@/components/monitor-watch'
import { Button } from '@/components/ui/button'
import { InputGroup, InputGroupAddon, InputGroupInput } from '@/components/ui/input-group'
import { Label as FieldLabel } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { artistFacts } from '@/lib/format'

type TypeTab = 'all' | TypeBucket

/** Warp lists 1,245 groups; a page of this many keeps the table quick to scan. */
const PAGE_SIZE = 100

function LabelSkeleton() {
  return (
    <div className="flex flex-col gap-6" aria-busy="true">
      <Skeleton className="h-10 w-72" />
      <Skeleton className="h-4 w-56" />
      <Skeleton className="h-36 w-full rounded-xl" />
      <Skeleton className="h-64 w-full rounded-lg" />
    </div>
  )
}

export function Label() {
  const { mbid } = useParams({ from: '/label/$mbid' })
  // Poll while discovery for a just-saved watch is still adding albums.
  const label = useQuery({
    queryKey: ['label', mbid],
    queryFn: () => api.label(mbid),
    refetchInterval: (q) => (q.state.data?.watch?.discovering ? 1000 : false),
  })
  const [tab, setTab] = useState<TypeTab>('all')
  const [missingOnly, setMissingOnly] = useState(false)
  const [monitoredOnly, setMonitoredOnly] = useState(false)
  const [q, setQ] = useState('')
  const [page, setPage] = useState(1)

  const groups = label.data?.release_groups
  const term = q.trim().toLowerCase()
  // Before the type tab, so each tab's count reflects the other filters.
  const matching = useMemo(
    () =>
      (groups ?? []).filter(
        (g) =>
          (!missingOnly || !g.owned) &&
          (!monitoredOnly || g.in_filter) &&
          (!term || g.title.toLowerCase().includes(term) || g.artist.toLowerCase().includes(term)),
      ),
    [groups, missingOnly, monitoredOnly, term],
  )
  const counts = useMemo(() => {
    const c: Record<TypeTab, number> = { all: matching.length, Album: 0, EP: 0, Single: 0, Other: 0 }
    for (const g of matching) c[bucketOf(g)]++
    return c
  }, [matching])
  const filtered = tab === 'all' ? matching : matching.filter((g) => bucketOf(g) === tab)
  // Sorted before paging, so a header orders the whole catalogue, not one page.
  const { sort, rows: visible = [] } = useSorted(filtered, LABEL_SORT)
  const pages = Math.max(1, Math.ceil(visible.length / PAGE_SIZE))
  const current = Math.min(page, pages)
  const rows = visible.slice((current - 1) * PAGE_SIZE, current * PAGE_SIZE)
  // Any filter change starts again at page 1.
  const reset = <T,>(set: (v: T) => void) => (v: T) => {
    set(v)
    setPage(1)
  }

  if (label.isPending) return <section className="mx-auto max-w-5xl"><LabelSkeleton /></section>
  if (label.isError) {
    return (
      <section className="mx-auto max-w-5xl py-16 text-center">
        <p role="alert" className="text-destructive">{label.error.message}</p>
        <Link to="/labels" className="mt-3 inline-block text-sm text-primary hover:underline">Back to labels</Link>
      </section>
    )
  }

  const data = label.data
  const l = data.label
  const facts = [...artistFacts(l), `${l.release_count.toLocaleString()} releases`]

  return (
    <section className="mx-auto max-w-5xl">
      <Link to="/labels" className="mb-4 inline-flex items-center gap-1 text-sm text-muted-foreground hover:text-foreground">
        <ChevronLeftIcon className="size-4" />
        Labels
      </Link>
      <header className="mb-6 flex flex-wrap items-start justify-between gap-4">
        <div className="min-w-0">
          <h1 className="font-heading text-4xl font-semibold tracking-tight text-balance">{l.name}</h1>
          <p className="mt-1.5 text-sm text-muted-foreground">
            {l.disambiguation && <span className="text-foreground/80">{l.disambiguation}. </span>}
            {facts.join(', ')}
          </p>
        </div>
        <MonitorWatch key={data.watch?.id ?? 'none'} kind="label" mbid={l.mbid} name={l.name} watch={data.watch} filter={data.filter} />
      </header>

      <LibraryUnavailable available={data.library_available} />
      <CompletenessMeter page={data} subject="label" />

      <div className="mt-8 mb-5 flex flex-wrap items-center justify-between gap-4">
        <Tabs value={tab} onValueChange={(v) => reset(setTab)(v as TypeTab)}>
          <TabsList aria-label="Release type">
            <TabsTrigger value="all" className="px-2.5">All <span className="text-muted-foreground tabular-nums">{counts.all}</span></TabsTrigger>
            {TYPE_BUCKETS.map((b) => (
              <TabsTrigger key={b} value={b} className="px-2.5" disabled={counts[b] === 0}>
                {BUCKET_TITLE[b].replace(' releases', '')} <span className="text-muted-foreground tabular-nums">{counts[b]}</span>
              </TabsTrigger>
            ))}
          </TabsList>
        </Tabs>
        <div className="flex items-center gap-5">
          <FieldLabel className="font-normal">
            <Switch checked={missingOnly} onCheckedChange={reset(setMissingOnly)} />
            Missing only
          </FieldLabel>
          <FieldLabel className="font-normal">
            <Switch checked={monitoredOnly} onCheckedChange={reset(setMonitoredOnly)} />
            Monitored types only
          </FieldLabel>
        </div>
      </div>
      <InputGroup className="mb-4 max-w-sm">
        <InputGroupAddon>
          <SearchIcon />
        </InputGroupAddon>
        <InputGroupInput placeholder="Filter by title or artist" value={q} onChange={(e) => reset(setQ)(e.target.value)} />
      </InputGroup>

      {rows.length === 0 ? (
        <div className="rounded-xl border border-dashed px-6 py-14 text-center text-sm text-muted-foreground">
          {data.release_groups.length === 0
            ? 'MusicBrainz lists no release groups on this label.'
            : missingOnly
              ? 'Nothing missing here. Every release group in view is in your library.'
              : 'No release groups match these filters.'}
        </div>
      ) : (
        <LabelReleaseTable groups={rows} sort={sort} />
      )}
      {pages > 1 && (
        <nav aria-label="Pages" className="mt-4 flex items-center justify-end gap-2 text-sm">
          <Button variant="outline" size="sm" disabled={current <= 1} onClick={() => setPage(current - 1)}>
            <ChevronLeftIcon />
            Previous
          </Button>
          <span className="px-2 text-muted-foreground tabular-nums">
            Page {current} of {pages}
          </span>
          <Button variant="outline" size="sm" disabled={current >= pages} onClick={() => setPage(current + 1)}>
            Next
            <ChevronRightIcon />
          </Button>
        </nav>
      )}
    </section>
  )
}

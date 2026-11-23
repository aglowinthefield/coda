import { useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link, useParams } from '@tanstack/react-router'
import { ChevronLeftIcon } from 'lucide-react'
import { api } from '@/api'
import { CompletenessMeter } from '@/components/artist/completeness-meter'
import { BUCKET_TITLE, TYPE_BUCKETS, bucketOf, byYear, type TypeBucket } from '@/components/artist/groups'
import { MonitorWatch } from '@/components/monitor-watch'
import { ReleaseGroupTable } from '@/components/artist/release-group-table'
import { LibraryUnavailable } from '@/components/library-unavailable'
import { Label } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { artistFacts } from '@/lib/format'

type TypeTab = 'all' | TypeBucket

function ArtistSkeleton() {
  return (
    <div className="flex flex-col gap-6" aria-busy="true">
      <Skeleton className="h-10 w-72" />
      <Skeleton className="h-4 w-56" />
      <Skeleton className="h-36 w-full rounded-xl" />
      <Skeleton className="h-64 w-full rounded-lg" />
    </div>
  )
}

export function Artist() {
  const { mbid } = useParams({ from: '/artist/$mbid' })
  // While discovery runs for a just-saved watch, the wanted albums are still
  // landing; poll so the switches turn on without a manual refresh.
  const artist = useQuery({
    queryKey: ['artist', mbid],
    queryFn: () => api.artist(mbid),
    refetchInterval: (q) => (q.state.data?.watch?.discovering ? 1000 : false),
  })
  const [tab, setTab] = useState<TypeTab>('all')
  const [missingOnly, setMissingOnly] = useState(false)
  const [monitoredOnly, setMonitoredOnly] = useState(false)

  const groups = artist.data?.release_groups
  const visible = useMemo(
    () => (groups ?? []).filter((g) => (!missingOnly || !g.owned) && (!monitoredOnly || g.in_filter)).sort(byYear),
    [groups, missingOnly, monitoredOnly],
  )
  const counts = useMemo(() => {
    const c: Record<TypeTab, number> = { all: visible.length, Album: 0, EP: 0, Single: 0, Other: 0 }
    for (const g of visible) c[bucketOf(g)]++
    return c
  }, [visible])

  if (artist.isPending)
    return (
      <section className="mx-auto max-w-5xl">
        <ArtistSkeleton />
      </section>
    )
  if (artist.isError) {
    return (
      <section className="mx-auto max-w-5xl py-16 text-center">
        <p role="alert" className="text-destructive">
          {artist.error.message}
        </p>
        <Link to="/library" className="mt-3 inline-block text-sm text-primary hover:underline">
          Back to the library
        </Link>
      </section>
    )
  }

  const page = artist.data
  const a = page.artist
  const facts = artistFacts(a)
  const buckets = TYPE_BUCKETS.filter((b) => (tab === 'all' || tab === b) && counts[b] > 0)

  return (
    <section className="mx-auto max-w-5xl">
      <Link
        to="/library"
        className="mb-4 inline-flex items-center gap-1 text-sm text-muted-foreground hover:text-foreground"
      >
        <ChevronLeftIcon className="size-4" />
        Library
      </Link>
      <header className="mb-6 flex flex-wrap items-start justify-between gap-4">
        <div className="min-w-0">
          <h1 className="font-heading text-4xl font-semibold tracking-tight text-balance">{a.name}</h1>
          <p className="mt-1.5 text-sm text-muted-foreground">
            {a.disambiguation && <span className="text-foreground/80">{a.disambiguation}. </span>}
            {facts.join(', ')}
            {a.sort_name !== a.name && <span className="ml-2 opacity-70">({a.sort_name})</span>}
          </p>
        </div>
        <MonitorWatch
          key={page.watch?.id ?? 'none'}
          kind="artist"
          mbid={a.mbid}
          name={a.name}
          watch={page.watch}
          filter={page.filter}
        />
      </header>

      <LibraryUnavailable available={page.library_available} />
      <CompletenessMeter page={page} />

      <div className="mt-8 mb-5 flex flex-wrap items-center justify-between gap-4">
        <Tabs value={tab} onValueChange={(v) => setTab(v as TypeTab)}>
          <TabsList aria-label="Release type">
            <TabsTrigger value="all" className="px-2.5">
              All <span className="text-muted-foreground tabular-nums">{counts.all}</span>
            </TabsTrigger>
            {TYPE_BUCKETS.map((b) => (
              <TabsTrigger key={b} value={b} className="px-2.5" disabled={counts[b] === 0}>
                {BUCKET_TITLE[b].replace(' releases', '')}{' '}
                <span className="text-muted-foreground tabular-nums">{counts[b]}</span>
              </TabsTrigger>
            ))}
          </TabsList>
        </Tabs>
        <div className="flex items-center gap-5">
          <Label className="font-normal">
            <Switch checked={missingOnly} onCheckedChange={setMissingOnly} />
            Missing only
          </Label>
          <Label className="font-normal">
            <Switch checked={monitoredOnly} onCheckedChange={setMonitoredOnly} />
            Monitored types only
          </Label>
        </div>
      </div>

      {buckets.length === 0 ? (
        <div className="rounded-xl border border-dashed px-6 py-14 text-center text-sm text-muted-foreground">
          {page.release_groups.length === 0
            ? 'MusicBrainz lists no release groups led by this artist.'
            : missingOnly
              ? 'Nothing missing here. Every release group in view is in your library.'
              : 'No release groups match these filters.'}
        </div>
      ) : (
        <div className="flex flex-col gap-8">
          {buckets.map((b) => (
            <ReleaseGroupTable key={b} bucket={b} groups={visible.filter((g) => bucketOf(g) === b)} />
          ))}
        </div>
      )}
    </section>
  )
}

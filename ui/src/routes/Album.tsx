import { Fragment, useState } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { Link, useParams, useSearch } from '@tanstack/react-router'
import { api, type Album as AlbumData } from '@/api'
import { AlbumMonitorToggle } from '@/components/album-monitor-toggle'
import { AlbumStatus } from '@/components/album-status'
import { Attempts } from '@/components/album/attempts'
import { ACTIVE_GRAB, Grabs } from '@/components/album/grabs'
import { HistoryTimeline } from '@/components/album/history'
import { LibraryCopies } from '@/components/album/library-copies'
import { ReleasesTable } from '@/components/album/releases-table'
import type { PendingSearch } from '@/components/album/pending-search'
import { SearchNowButton } from '@/components/album/search-now'
import { AlbumSection } from '@/components/album/section'
import { Tracklist } from '@/components/album/tracklist'
import { LibraryUnavailable } from '@/components/library-unavailable'
import { Badge } from '@/components/ui/badge'
import { Skeleton } from '@/components/ui/skeleton'
import { formatDuration, plural } from '@/lib/format'

export interface AlbumSearch {
  release?: string
}

/** Each credited artist links to their page; join phrases stay as printed. */
function Credit({ album }: { album: AlbumData }) {
  if (album.artists.length === 0) return <>{album.artist_credit}</>
  return (
    <>
      {album.artists.map((a) => (
        <Fragment key={`${a.mbid}-${a.credited_as}`}>
          <Link
            to="/artist/$mbid"
            params={{ mbid: a.mbid }}
            className="text-foreground hover:text-primary hover:underline underline-offset-4"
          >
            {a.credited_as}
          </Link>
          {a.join_phrase}
        </Fragment>
      ))}
    </>
  )
}

function AlbumSkeleton() {
  return (
    <div className="flex flex-col gap-6" aria-busy="true">
      <Skeleton className="h-4 w-40" />
      <Skeleton className="h-10 w-96" />
      <Skeleton className="h-4 w-64" />
      <div className="grid gap-8 lg:grid-cols-[3fr_2fr]">
        <Skeleton className="h-72 rounded-lg" />
        <Skeleton className="h-72 rounded-lg" />
      </div>
    </div>
  )
}

export function Album() {
  const { rgMbid } = useParams({ from: '/album/$rgMbid' })
  const { release } = useSearch({ from: '/album/$rgMbid' })
  const [pending, setPending] = useState<PendingSearch | null>(null)
  const album = useQuery({
    queryKey: ['album', rgMbid, release ?? null],
    queryFn: () => api.album(rgMbid, release),
    placeholderData: keepPreviousData,
    // Poll while a search this page started runs (3 s), or while a download
    // moves (5 s; the monitor itself polls slskd every 15 s).
    refetchInterval: (q) => (pending ? 3000 : q.state.data?.grabs.some((g) => ACTIVE_GRAB.has(g.state)) ? 5000 : false),
  })

  if (album.isPending)
    return (
      <section className="mx-auto max-w-6xl">
        <AlbumSkeleton />
      </section>
    )
  if (album.isError) {
    return (
      <section className="mx-auto max-w-6xl py-16 text-center">
        <p role="alert" className="text-destructive">
          {album.error.message}
        </p>
        <Link to="/library" className="mt-3 inline-block text-sm text-primary hover:underline">
          Back to the library
        </Link>
      </section>
    )
  }

  const a = album.data
  const chosen = a.releases.find((r) => r.mbid === a.tracklist.release_mbid)
  const runtime = a.tracklist.tracks.reduce((s, t) => s + (t.length_ms ?? 0), 0)
  const types = [a.primary_type, ...a.secondary_types].filter(Boolean) as string[]
  const firstArtist = a.artists[0]
  // Mirrors the server's checks (grab.rs): a wanted row waiting on a person,
  // nothing in flight. The server re-checks and answers 409 otherwise.
  const grabbable =
    !a.owned &&
    (a.wanted?.state === 'candidates' || a.wanted?.state === 'unavailable') &&
    !a.grabs.some((g) => ACTIVE_GRAB.has(g.state))

  return (
    <section className="mx-auto max-w-6xl">
      {firstArtist && (
        <Link
          to="/artist/$mbid"
          params={{ mbid: firstArtist.mbid }}
          className="mb-4 inline-flex text-sm text-muted-foreground hover:text-foreground"
        >
          ‹ {firstArtist.name}
        </Link>
      )}
      <LibraryUnavailable available={a.library_available} />
      <header className="mb-8 flex flex-wrap items-start justify-between gap-x-6 gap-y-4">
        <div className="min-w-0">
          <h1 className="font-heading text-4xl font-semibold tracking-tight text-balance">{a.title}</h1>
          <p className="mt-1.5 text-lg text-muted-foreground">
            <Credit album={a} />
          </p>
          <div className="mt-3 flex flex-wrap items-center gap-2 text-sm text-muted-foreground">
            <AlbumStatus owned={a.owned} wanted={a.wanted} />
            {types.map((t) => (
              <Badge key={t} variant="outline" className="text-muted-foreground">
                {t}
              </Badge>
            ))}
            {a.first_year && <span className="tabular-nums">{a.first_year}</span>}
            <span>{plural(a.releases.length, 'release')}</span>
          </div>
        </div>
        <div className="flex items-center gap-4">
          <SearchNowButton album={a} pending={pending} onPending={setPending} />
          {(!a.owned || (a.wanted && a.wanted.state !== 'paused' && a.wanted.state !== 'owned')) && (
            <label className="flex items-center gap-2 text-sm">
              <AlbumMonitorToggle rgMbid={a.rg_mbid} title={a.title} owned={a.owned} wanted={a.wanted} size="default" />
              Monitored
            </label>
          )}
        </div>
      </header>

      <div className="grid gap-x-8 gap-y-10 lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
        <div className="flex min-w-0 flex-col gap-10">
          {a.releases.length > 0 && (
            <AlbumSection title="Releases" aside="Choose one to see its tracklist">
              <ReleasesTable rgMbid={a.rg_mbid} releases={a.releases} selected={a.tracklist.release_mbid} />
            </AlbumSection>
          )}
          {a.grabs.length > 0 && (
            <AlbumSection title="Downloads">
              <Grabs grabs={a.grabs} />
            </AlbumSection>
          )}
          {(a.attempts.length > 0 || a.wanted) && (
            <AlbumSection
              title="Search attempts"
              aside={a.attempts.length > 0 ? 'Every folder scored, rejected ones included' : undefined}
            >
              {a.attempts.length > 0 ? (
                <Attempts attempts={a.attempts} grabbable={grabbable} />
              ) : (
                <p className="rounded-lg border border-dashed px-4 py-8 text-center text-sm text-muted-foreground">
                  coda has not searched for this yet.
                </p>
              )}
            </AlbumSection>
          )}
        </div>

        <div className="flex min-w-0 flex-col gap-10">
          <AlbumSection
            title="Tracklist"
            aside={
              chosen && (
                <span className="tabular-nums">
                  {[chosen.date, chosen.country, chosen.format].filter(Boolean).join(', ')}
                  {runtime > 0 && `, ${formatDuration(runtime)}`}
                </span>
              )
            }
          >
            <Tracklist tracks={a.tracklist.tracks} albumArtist={a.artist_credit} />
          </AlbumSection>
          {a.library.length > 0 && (
            <AlbumSection title="In your library">
              <LibraryCopies copies={a.library} />
            </AlbumSection>
          )}
          {a.history.length > 0 && (
            <AlbumSection title="History">
              <HistoryTimeline history={a.history} />
            </AlbumSection>
          )}
        </div>
      </div>
    </section>
  )
}

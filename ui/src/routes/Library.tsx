import { useEffect, useState } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { Link, useNavigate, useSearch } from '@tanstack/react-router'
import { ChevronLeftIcon, ChevronRightIcon, EyeIcon, SearchIcon } from 'lucide-react'
import { api, type LibraryArtist } from '@/api'
import { AddArtistDialog } from '@/components/add-artist-dialog'
import { MessageRow, SkeletonRows, TableFrame } from '@/components/data-table-frame'
import { PageHeader } from '@/components/page-header'
import { Button } from '@/components/ui/button'
import { InputGroup, InputGroupAddon, InputGroupInput } from '@/components/ui/input-group'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { useDebouncedValue } from '@/hooks/use-debounced-value'

export const LIBRARY_PAGE_SIZE = 50
const COLUMNS = 3

export interface LibrarySearch {
  q?: string
  page?: number
}

function ArtistName({ artist }: { artist: LibraryArtist }) {
  const sort = artist.sort_name && artist.sort_name !== artist.name ? artist.sort_name : null
  if (!artist.mbid) {
    return (
      <Tooltip>
        <TooltipTrigger asChild>
          <span className="cursor-help text-muted-foreground decoration-dotted underline-offset-4 hover:underline">
            {artist.name}
          </span>
        </TooltipTrigger>
        <TooltipContent className="max-w-xs">
          beets has these albums without a MusicBrainz artist ID, so there is no artist page to open. Re-import or run
          `beet mbsync` to link them.
        </TooltipContent>
      </Tooltip>
    )
  }
  return (
    <Link
      to="/artist/$mbid"
      params={{ mbid: artist.mbid }}
      className="font-medium after:absolute after:inset-0 hover:text-primary focus-visible:outline-none"
    >
      {artist.name}
      {sort && <span className="ml-2 text-xs font-normal text-muted-foreground">{sort}</span>}
    </Link>
  )
}

export function Library() {
  const search = useSearch({ from: '/library' })
  const navigate = useNavigate({ from: '/library' })
  const page = Math.max(1, search.page ?? 1)
  const [q, setQ] = useState(search.q ?? '')
  const term = useDebouncedValue(q.trim(), 250)

  // URL follows the debounced box, so back/forward and reloads keep the query.
  useEffect(() => {
    if (term === (search.q ?? '')) return
    void navigate({ search: { q: term || undefined, page: undefined }, replace: true })
  }, [term, search.q, navigate])

  const artists = useQuery({
    queryKey: ['library-artists', search.q ?? '', page],
    queryFn: () => api.libraryArtists(search.q ?? '', LIBRARY_PAGE_SIZE, (page - 1) * LIBRARY_PAGE_SIZE),
    placeholderData: keepPreviousData,
  })

  const total = artists.data?.total ?? 0
  const pages = Math.max(1, Math.ceil(total / LIBRARY_PAGE_SIZE))
  const first = total === 0 ? 0 : (page - 1) * LIBRARY_PAGE_SIZE + 1
  const last = Math.min(total, page * LIBRARY_PAGE_SIZE)
  const goto = (p: number) => void navigate({ search: (s: LibrarySearch) => ({ ...s, page: p > 1 ? p : undefined }) })

  return (
    <section className="mx-auto max-w-5xl">
      <PageHeader
        title="Library"
        description="Artists in your beets library. Open one to see what you own, what coda wants, and what is missing."
        actions={<AddArtistDialog />}
      />
      <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
        <InputGroup className="max-w-sm">
          <InputGroupAddon>
            <SearchIcon />
          </InputGroupAddon>
          <InputGroupInput
            placeholder="Filter artists"
            aria-label="Filter artists"
            value={q}
            onChange={(e) => setQ(e.target.value)}
          />
        </InputGroup>
        {artists.data && (
          <p className="text-sm text-muted-foreground tabular-nums">
            {total === 0 ? 'No artists' : `${first}–${last} of ${total} artists`}
          </p>
        )}
      </div>
      <TableFrame>
        <Table className={artists.isPlaceholderData ? 'opacity-60 transition-opacity' : undefined}>
          <TableHeader>
            <TableRow>
              <TableHead>Artist</TableHead>
              <TableHead className="w-24 text-right">Albums</TableHead>
              <TableHead className="w-36">Monitoring</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {artists.isPending && <SkeletonRows columns={COLUMNS} rows={10} />}
            {artists.isError && (
              <MessageRow columns={COLUMNS}>
                <span role="alert" className="text-destructive">{artists.error.message}</span>
              </MessageRow>
            )}
            {artists.data?.artists.length === 0 && (
              <MessageRow columns={COLUMNS}>
                {search.q
                  ? `No library artist matches “${search.q}”. Add artist searches all of MusicBrainz.`
                  : 'beets has no albums yet.'}
              </MessageRow>
            )}
            {artists.data?.artists.map((a) => (
              <TableRow key={a.mbid ?? `name:${a.name}`} className="relative">
                <TableCell className="max-w-0 truncate">
                  <ArtistName artist={a} />
                </TableCell>
                <TableCell className="text-right tabular-nums">{a.album_count}</TableCell>
                <TableCell>
                  {a.watch_id != null ? (
                    <span className="flex items-center gap-1.5 text-sm text-primary">
                      <EyeIcon className="size-3.5" />
                      Monitored
                    </span>
                  ) : (
                    <span className="text-sm text-muted-foreground/60">Not monitored</span>
                  )}
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </TableFrame>
      {pages > 1 && (
        <nav aria-label="Pages" className="mt-4 flex items-center justify-end gap-2 text-sm">
          <Button variant="outline" size="sm" disabled={page <= 1} onClick={() => goto(page - 1)}>
            <ChevronLeftIcon />
            Previous
          </Button>
          <span className="px-2 text-muted-foreground tabular-nums">
            Page {page} of {pages}
          </span>
          <Button variant="outline" size="sm" disabled={page >= pages} onClick={() => goto(page + 1)}>
            Next
            <ChevronRightIcon />
          </Button>
        </nav>
      )}
    </section>
  )
}

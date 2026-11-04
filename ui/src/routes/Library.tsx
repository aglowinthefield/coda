import { useEffect, useState } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { Link, useNavigate, useSearch } from '@tanstack/react-router'
import {
  ArrowDownIcon,
  ArrowUpIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  Columns3Icon,
  EyeIcon,
  SearchIcon,
} from 'lucide-react'
import type { ReactNode } from 'react'
import { api, type LibraryArtist, type LibrarySortKey, type SortOrder } from '@/api'
import { AddArtistDialog } from '@/components/add-artist-dialog'
import { MessageRow, SkeletonRows, TableFrame } from '@/components/data-table-frame'
import { PageHeader } from '@/components/page-header'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { InputGroup, InputGroupAddon, InputGroupInput } from '@/components/ui/input-group'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { useDebouncedValue } from '@/hooks/use-debounced-value'

export const LIBRARY_PAGE_SIZE = 50

export interface LibrarySearch {
  q?: string
  page?: number
  /** Absent means sort name, ascending. */
  sort?: LibrarySortKey
  /** Absent means the key's natural direction: A–Z for names, biggest/newest first otherwise. */
  order?: SortOrder
}

const naturalOrder = (key: LibrarySortKey): SortOrder => (key === 'name' ? 'asc' : 'desc')

type ColumnId = 'albums' | 'latest_release' | 'mb_latest_release' | 'last_added' | 'genre' | 'monitoring'

interface Column {
  id: ColumnId
  label: string
  sort?: LibrarySortKey
  className?: string
  cell: (a: LibraryArtist) => ReactNode
}

const dash = <span className="text-muted-foreground/60">—</span>

// The artist name is always shown; everything after it can be hidden.
const COLUMNS: Column[] = [
  {
    id: 'albums',
    label: 'Albums',
    sort: 'album_count',
    className: 'w-24 text-right tabular-nums',
    cell: (a) => a.album_count,
  },
  {
    id: 'latest_release',
    label: 'Latest release',
    sort: 'latest_release',
    className: 'w-32 tabular-nums',
    cell: (a) => a.latest_release ?? dash,
  },
  {
    id: 'mb_latest_release',
    label: 'Newest on MusicBrainz',
    sort: 'mb_latest_release',
    className: 'w-40 tabular-nums',
    cell: (a) => a.mb_latest_release ?? dash,
  },
  {
    id: 'last_added',
    label: 'Last added',
    sort: 'last_added',
    className: 'w-32 tabular-nums',
    cell: (a) =>
      a.last_added ? <span title={new Date(a.last_added).toLocaleString()}>{localDate(a.last_added)}</span> : dash,
  },
  {
    id: 'genre',
    label: 'Genre',
    className: 'w-36',
    cell: (a) =>
      a.top_genre ? (
        <span className="block max-w-32 truncate" title={a.top_genre}>
          {a.top_genre}
        </span>
      ) : (
        dash
      ),
  },
  {
    id: 'monitoring',
    label: 'Monitoring',
    className: 'w-36',
    cell: (a) =>
      a.watch_id != null ? (
        <span className="flex items-center gap-1.5 text-sm text-primary">
          <EyeIcon className="size-3.5" />
          Monitored
        </span>
      ) : (
        <span className="text-sm text-muted-foreground/60">Not monitored</span>
      ),
  },
]

/** YYYY-MM-DD in the browser's time zone, to match the release-date column. */
function localDate(iso: string): string {
  const d = new Date(iso)
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`
}

const COLUMNS_STORAGE_KEY = 'coda.library.hiddenColumns'

/** Hidden columns, kept per browser. Stored as the hidden set so a column added later shows by default. */
function useHiddenColumns() {
  const [hidden, setHidden] = useState<Set<ColumnId>>(() => {
    try {
      const raw = JSON.parse(localStorage.getItem(COLUMNS_STORAGE_KEY) ?? '[]') as unknown
      return new Set(Array.isArray(raw) ? (raw as ColumnId[]) : [])
    } catch {
      return new Set()
    }
  })
  const toggle = (id: ColumnId) =>
    setHidden((prev) => {
      const next = new Set(prev)
      if (!next.delete(id)) next.add(id)
      localStorage.setItem(COLUMNS_STORAGE_KEY, JSON.stringify([...next]))
      return next
    })
  return [hidden, toggle] as const
}

function SortableHead({
  label,
  sortKey,
  current,
  order,
  onSort,
  className,
}: {
  label: string
  sortKey: LibrarySortKey
  current: LibrarySortKey
  order: SortOrder
  onSort: (key: LibrarySortKey) => void
  className?: string
}) {
  const active = sortKey === current
  const Arrow = order === 'asc' ? ArrowUpIcon : ArrowDownIcon
  return (
    <TableHead className={className} aria-sort={active ? (order === 'asc' ? 'ascending' : 'descending') : 'none'}>
      <button
        type="button"
        onClick={() => onSort(sortKey)}
        className={`inline-flex items-center gap-1 hover:text-foreground ${active ? 'text-foreground' : ''}`}
      >
        {label}
        {active && <Arrow className="size-3.5" />}
      </button>
    </TableHead>
  )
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
  const sort = search.sort ?? 'name'
  const order = search.order ?? naturalOrder(sort)
  const [hidden, toggleColumn] = useHiddenColumns()
  const columns = COLUMNS.filter((c) => !hidden.has(c.id))
  const span = columns.length + 1
  const [q, setQ] = useState(search.q ?? '')
  const term = useDebouncedValue(q.trim(), 250)

  // URL follows the debounced box, so back/forward and reloads keep the query.
  useEffect(() => {
    if (term === (search.q ?? '')) return
    void navigate({ search: (s: LibrarySearch) => ({ ...s, q: term || undefined, page: undefined }), replace: true })
  }, [term, search.q, navigate])

  const artists = useQuery({
    queryKey: ['library-artists', search.q ?? '', sort, order, page],
    queryFn: () => api.libraryArtists(search.q ?? '', sort, order, LIBRARY_PAGE_SIZE, (page - 1) * LIBRARY_PAGE_SIZE),
    placeholderData: keepPreviousData,
  })

  const total = artists.data?.total ?? 0
  const pages = Math.max(1, Math.ceil(total / LIBRARY_PAGE_SIZE))
  const first = total === 0 ? 0 : (page - 1) * LIBRARY_PAGE_SIZE + 1
  const last = Math.min(total, page * LIBRARY_PAGE_SIZE)
  const goto = (p: number) => void navigate({ search: (s: LibrarySearch) => ({ ...s, page: p > 1 ? p : undefined }) })
  // Same column flips direction; a new column starts in its natural direction.
  // Defaults stay out of the URL so the plain /library link is the default view.
  const onSort = (key: LibrarySortKey) => {
    const next: SortOrder = key === sort ? (order === 'asc' ? 'desc' : 'asc') : naturalOrder(key)
    void navigate({
      search: (s: LibrarySearch) => ({
        ...s,
        page: undefined,
        sort: key === 'name' ? undefined : key,
        order: next === naturalOrder(key) ? undefined : next,
      }),
    })
  }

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
        <div className="flex items-center gap-3">
          {artists.data && (
            <p className="text-sm text-muted-foreground tabular-nums">
              {total === 0 ? 'No artists' : `${first}–${last} of ${total} artists`}
            </p>
          )}
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="outline" size="sm">
                <Columns3Icon />
                Columns
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuLabel>Show columns</DropdownMenuLabel>
              <DropdownMenuSeparator />
              {COLUMNS.map((c) => (
                <DropdownMenuCheckboxItem
                  key={c.id}
                  checked={!hidden.has(c.id)}
                  onCheckedChange={() => toggleColumn(c.id)}
                  onSelect={(e) => e.preventDefault()}
                >
                  {c.label}
                </DropdownMenuCheckboxItem>
              ))}
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      </div>
      <TableFrame>
        <Table className={artists.isPlaceholderData ? 'opacity-60 transition-opacity' : undefined}>
          <TableHeader>
            <TableRow>
              <SortableHead label="Artist" sortKey="name" current={sort} order={order} onSort={onSort} />
              {columns.map((c) =>
                c.sort ? (
                  <SortableHead
                    key={c.id}
                    label={c.label}
                    sortKey={c.sort}
                    current={sort}
                    order={order}
                    onSort={onSort}
                    className={c.className}
                  />
                ) : (
                  <TableHead key={c.id} className={c.className}>
                    {c.label}
                  </TableHead>
                ),
              )}
            </TableRow>
          </TableHeader>
          <TableBody>
            {artists.isPending && <SkeletonRows columns={span} rows={10} />}
            {artists.isError && (
              <MessageRow columns={span}>
                <span role="alert" className="text-destructive">{artists.error.message}</span>
              </MessageRow>
            )}
            {artists.data?.artists.length === 0 && (
              <MessageRow columns={span}>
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
                {columns.map((c) => (
                  <TableCell key={c.id} className={c.className}>
                    {c.cell(a)}
                  </TableCell>
                ))}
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

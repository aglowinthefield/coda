import { useEffect, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { LoaderCircleIcon, SearchIcon } from 'lucide-react'
import { api } from '@/api'
import { ArtistHitSummary } from '@/components/artist-hit'
import {
  Command,
  CommandDialog,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from '@/components/ui/command'
import { useDebouncedValue } from '@/hooks/use-debounced-value'
import { NAV } from '@/lib/nav'
import { matchLibraryArtists } from '@/lib/library-match'
import { plural } from '@/lib/format'

const LIBRARY_PAGE = 500

/**
 * Every artist in the library, fetched once when the palette first opens and
 * matched in the browser, so artists you own appear instantly however slow
 * the link to the server is.
 */
function useLibraryArtists(enabled: boolean) {
  return useQuery({
    queryKey: ['library-artists-all'],
    queryFn: async () => {
      const first = await api.libraryArtists('', 'name', 'asc', LIBRARY_PAGE, 0)
      const pages = Math.ceil(first.total / LIBRARY_PAGE)
      const rest = await Promise.all(
        Array.from({ length: Math.max(0, pages - 1) }, (_, i) =>
          api.libraryArtists('', 'name', 'asc', LIBRARY_PAGE, (i + 1) * LIBRARY_PAGE),
        ),
      )
      return [first, ...rest].flatMap((p) => p.artists)
    },
    enabled,
    staleTime: 5 * 60_000,
  })
}

/**
 * Global search: page jumps, artists in your library (matched locally, shown
 * at once), and MusicBrainz artists as you type. Enter on an artist opens
 * their page. MB already ranks the hits (aliases and CJK names included), so
 * cmdk's own filter is off and page jumps are matched by hand.
 */
export function SearchPalette() {
  const [open, setOpen] = useState(false)
  const [q, setQ] = useState('')
  const term = useDebouncedValue(q.trim(), 250)
  const navigate = useNavigate()
  const artists = useQuery({
    queryKey: ['artist-search', term],
    queryFn: () => api.searchArtists(term, 8),
    enabled: open && term.length >= 2,
    staleTime: 60_000,
  })
  const library = useLibraryArtists(open)
  const owned = matchLibraryArtists(library.data ?? [], q, 5)
  const ownedIds = new Set(owned.map((a) => a.mbid))
  const mbHits = artists.data?.filter((h) => !ownedIds.has(h.mbid)) ?? []
  const pages = NAV.filter((n) => n.label.toLowerCase().includes(q.trim().toLowerCase()))
  const searching = term.length >= 2 && (artists.isFetching || term !== q.trim())

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === 'k' && (e.metaKey || e.ctrlKey)) {
        e.preventDefault()
        setOpen((o) => !o)
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

  return (
    <>
      <button
        type="button"
        onClick={() => setOpen(true)}
        className="flex h-8 w-full max-w-sm items-center gap-2 rounded-md border border-input bg-background/60 px-2.5 text-sm text-muted-foreground transition-colors hover:bg-accent hover:text-accent-foreground focus-visible:ring-[3px] focus-visible:ring-ring/50 focus-visible:outline-none"
      >
        <SearchIcon className="size-4" />
        <span className="flex-1 text-left">Search artists and albums</span>
        <kbd className="pointer-events-none hidden rounded border bg-muted px-1.5 font-sans text-[0.7rem] text-muted-foreground sm:inline-block">
          Ctrl K
        </kbd>
      </button>
      <CommandDialog
        open={open}
        onOpenChange={(o) => {
          setOpen(o)
          if (!o) setQ('')
        }}
        title="Search"
        description="Search coda"
      >
        <Command shouldFilter={false}>
          <CommandInput placeholder="Search artists…" value={q} onValueChange={setQ} />
          <CommandList>
            {!searching && owned.length === 0 && (
              <CommandEmpty>{term.length >= 2 ? `No artist matches “${term}”.` : 'Type an artist name.'}</CommandEmpty>
            )}
            {owned.length > 0 && (
              <CommandGroup heading="In your library">
                {owned.map((a) => (
                  <CommandItem
                    key={a.mbid}
                    value={`library-${a.mbid}`}
                    onSelect={() => {
                      setOpen(false)
                      setQ('')
                      void navigate({ to: '/artist/$mbid', params: { mbid: a.mbid } })
                    }}
                  >
                    <span className="min-w-0 flex-1 truncate font-medium">{a.name}</span>
                    <span className="shrink-0 text-xs text-state-owned">{plural(a.album_count, 'album')} owned</span>
                  </CommandItem>
                ))}
              </CommandGroup>
            )}
            {searching && mbHits.length === 0 && (
              <div className="flex items-center justify-center gap-2 py-6 text-sm text-muted-foreground">
                <LoaderCircleIcon className="size-4 animate-spin" />
                Searching the MusicBrainz copy
              </div>
            )}
            {artists.isError && <p className="px-3 py-2 text-sm text-destructive">{artists.error.message}</p>}
            {term.length >= 2 && mbHits.length > 0 && (
              <CommandGroup heading={owned.length > 0 ? 'More artists' : 'Artists'}>
                {mbHits.map((hit) => (
                  <CommandItem
                    key={hit.mbid}
                    value={hit.mbid}
                    onSelect={() => {
                      setOpen(false)
                      setQ('')
                      void navigate({ to: '/artist/$mbid', params: { mbid: hit.mbid } })
                    }}
                  >
                    <ArtistHitSummary hit={hit} />
                  </CommandItem>
                ))}
              </CommandGroup>
            )}
            {pages.length > 0 && (
              <CommandGroup heading="Go to">
                {pages.map((item) => (
                  <CommandItem
                    key={item.to}
                    value={item.to}
                    onSelect={() => {
                      setOpen(false)
                      setQ('')
                      void navigate({ to: item.to })
                    }}
                  >
                    <item.icon />
                    {item.label}
                  </CommandItem>
                ))}
              </CommandGroup>
            )}
          </CommandList>
        </Command>
      </CommandDialog>
    </>
  )
}

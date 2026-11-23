import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { PlusIcon, SearchIcon } from 'lucide-react'
import { api } from '@/api'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog'
import { InputGroup, InputGroupAddon, InputGroupInput } from '@/components/ui/input-group'
import { Skeleton } from '@/components/ui/skeleton'
import { useDebouncedValue } from '@/hooks/use-debounced-value'
import { artistFacts } from '@/lib/format'

/**
 * Find any MusicBrainz label and open its page; watching happens there,
 * where the album types can be chosen.
 */
export function AddLabelDialog() {
  const [open, setOpen] = useState(false)
  const [q, setQ] = useState('')
  const term = useDebouncedValue(q.trim(), 300)
  const navigate = useNavigate()
  const hits = useQuery({
    queryKey: ['label-search', term],
    queryFn: () => api.searchLabels(term, 15),
    enabled: term.length >= 2,
    staleTime: 60_000,
  })

  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button>
          <PlusIcon />
          Add label
        </Button>
      </DialogTrigger>
      <DialogContent className="sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>Add label</DialogTitle>
          <DialogDescription>Search MusicBrainz, then monitor the label from its page.</DialogDescription>
        </DialogHeader>
        <InputGroup>
          <InputGroupAddon>
            <SearchIcon />
          </InputGroupAddon>
          <InputGroupInput autoFocus placeholder="Label name" value={q} onChange={(e) => setQ(e.target.value)} />
        </InputGroup>
        <div className="-mx-2 max-h-96 min-h-24 overflow-y-auto">
          {term.length < 2 && (
            <p className="px-2 py-6 text-center text-sm text-muted-foreground">Type at least two characters.</p>
          )}
          {hits.isFetching && !hits.data && (
            <div className="flex flex-col gap-3 px-2 py-2">
              {Array.from({ length: 4 }, (_, i) => (
                <Skeleton key={i} className="h-9 w-full" />
              ))}
            </div>
          )}
          {hits.isError && (
            <p role="alert" className="px-2 py-6 text-center text-sm text-destructive">
              {hits.error.message}
            </p>
          )}
          {term.length >= 2 && hits.data?.length === 0 && (
            <p className="px-2 py-6 text-center text-sm text-muted-foreground">
              No MusicBrainz label matches “{term}”.
            </p>
          )}
          {term.length >= 2 &&
            hits.data?.map((hit) => (
              <button
                key={hit.mbid}
                type="button"
                className="flex w-full items-center gap-3 rounded-md px-2 py-2 text-left text-sm hover:bg-accent focus-visible:bg-accent focus-visible:outline-none"
                onClick={() => {
                  setOpen(false)
                  void navigate({ to: '/label/$mbid', params: { mbid: hit.mbid } })
                }}
              >
                <span className="min-w-0 flex-1">
                  <span className="font-medium">{hit.name}</span>
                  {hit.disambiguation && <span className="text-muted-foreground"> ({hit.disambiguation})</span>}
                  <span className="block truncate text-xs text-muted-foreground">
                    {[...artistFacts(hit), `${hit.release_count.toLocaleString()} releases`].join(', ')}
                  </span>
                </span>
                {hit.watch_id != null && (
                  <Badge variant="outline" className="border-primary/40 text-primary">
                    Monitored
                  </Badge>
                )}
              </button>
            ))}
        </div>
      </DialogContent>
    </Dialog>
  )
}

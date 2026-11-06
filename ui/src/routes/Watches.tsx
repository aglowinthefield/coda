import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { toast } from 'sonner'
import { api, type Watch } from '@/api'
import { MessageRow, SkeletonRows, TableFrame } from '@/components/data-table-frame'
import { PageHeader } from '@/components/page-header'
import { SortHead } from '@/components/sort-head'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { type SortAccessors, useSorted } from '@/lib/use-sort'

const KINDS = ['label', 'series', 'artist', 'release_group'] as const
type WatchKind = (typeof KINDS)[number]

const COLUMNS = 5

type WatchSortKey = 'name' | 'kind' | 'wanted' | 'last_run'
const SORT: SortAccessors<Watch, WatchSortKey> = {
  name: (w) => w.name,
  kind: (w) => kindLabel(w.kind),
  wanted: (w) => w.wanted_count,
  last_run: (w) => w.last_run_at,
}

function kindLabel(kind: string) {
  return kind === 'release_group' ? 'Release group' : kind.charAt(0).toUpperCase() + kind.slice(1)
}

function displayLastRun(value: string | null | undefined) {
  return value ? new Date(value).toLocaleString() : 'Not yet run'
}

export function Watches() {
  const queryClient = useQueryClient()
  const watches = useQuery({
    queryKey: ['watches'],
    queryFn: api.watches,
    refetchInterval: (q) => (q.state.data?.some((w) => w.discovering) ? 2000 : false),
  })

  const { sort, rows } = useSorted(watches.data, SORT)
  const [kind, setKind] = useState<WatchKind>('label')
  const [mbid, setMbid] = useState('')
  const [addError, setAddError] = useState<string | null>(null)
  const [pendingDelete, setPendingDelete] = useState<Watch | null>(null)

  const addMutation = useMutation({
    mutationFn: () => api.addWatch(kind, mbid.trim()),
    onSuccess: (added) => {
      setMbid('')
      setAddError(null)
      toast.success(`Added watch: ${added.name}`)
      void queryClient.invalidateQueries({ queryKey: ['watches'] })
    },
    onError: (e: Error) => setAddError(e.message),
  })

  const deleteMutation = useMutation({
    mutationFn: (id: number) => api.deleteWatch(id),
    onSuccess: () => {
      setPendingDelete(null)
      void queryClient.invalidateQueries({ queryKey: ['watches'] })
    },
    onError: (e: Error) => {
      setPendingDelete(null)
      toast.error(`Could not remove watch: ${e.message}`)
    },
  })

  return (
    <section className="mx-auto max-w-5xl">
      <PageHeader title="Watches" description="Discovery sources and the wanted releases each has produced." />

      <TableFrame>
        <Table>
          <TableHeader>
            <TableRow>
              <SortHead label="Watch" sortKey="name" sort={sort} />
              <SortHead label="Kind" sortKey="kind" sort={sort} className="w-36" />
              <SortHead label="Wanted" sortKey="wanted" sort={sort} className="w-24 text-right" />
              <SortHead label="Last run" sortKey="last_run" sort={sort} className="w-48" />
              <TableHead className="w-24">
                <span className="sr-only">Actions</span>
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {watches.isPending && <SkeletonRows columns={COLUMNS} rows={4} />}
            {watches.isError && (
              <MessageRow columns={COLUMNS}>
                <span role="alert" className="text-destructive">
                  {watches.error.message}
                </span>
              </MessageRow>
            )}
            {watches.data?.length === 0 && (
              <MessageRow columns={COLUMNS}>No watches yet. Add a label, series or artist below.</MessageRow>
            )}
            {rows?.map((watch) => (
              <TableRow key={watch.id}>
                <TableCell className="font-medium">
                  {watch.kind === 'artist' ? (
                    <Link
                      to="/artist/$mbid"
                      params={{ mbid: watch.mbid }}
                      className="hover:text-primary hover:underline underline-offset-4"
                    >
                      {watch.name}
                    </Link>
                  ) : watch.kind === 'label' ? (
                    <Link
                      to="/label/$mbid"
                      params={{ mbid: watch.mbid }}
                      className="hover:text-primary hover:underline underline-offset-4"
                    >
                      {watch.name}
                    </Link>
                  ) : watch.kind === 'release_group' ? (
                    <Link
                      to="/album/$rgMbid"
                      params={{ rgMbid: watch.mbid }}
                      className="hover:text-primary hover:underline underline-offset-4"
                    >
                      {watch.name}
                    </Link>
                  ) : (
                    watch.name
                  )}
                  {!watch.enabled && (
                    <Badge variant="outline" className="ml-2 text-state-paused">
                      Paused
                    </Badge>
                  )}
                </TableCell>
                <TableCell className="text-muted-foreground">{kindLabel(watch.kind)}</TableCell>
                <TableCell className="text-right">{watch.wanted_count}</TableCell>
                <TableCell className="text-muted-foreground">
                  {watch.discovering ? 'Running now…' : displayLastRun(watch.last_run_at)}
                </TableCell>
                <TableCell className="text-right">
                  <Button
                    variant="ghost"
                    size="xs"
                    className="text-muted-foreground hover:text-destructive"
                    disabled={deleteMutation.isPending}
                    onClick={() => setPendingDelete(watch)}
                  >
                    Remove
                  </Button>
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </TableFrame>

      <Dialog open={pendingDelete != null} onOpenChange={(open) => !open && setPendingDelete(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Remove {pendingDelete?.name}?</DialogTitle>
            <DialogDescription>
              coda stops checking this {pendingDelete ? kindLabel(pendingDelete.kind).toLowerCase() : 'watch'} for
              new releases.
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <DialogClose asChild>
              <Button variant="outline">Cancel</Button>
            </DialogClose>
            <Button
              variant="destructive"
              disabled={deleteMutation.isPending}
              onClick={() => pendingDelete && deleteMutation.mutate(pendingDelete.id)}
            >
              {deleteMutation.isPending ? 'Removing…' : 'Remove watch'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <h2 className="mt-10 mb-3 font-heading text-lg font-semibold">Add watch</h2>
      <form
        className="flex flex-col gap-3"
        onSubmit={(e) => {
          e.preventDefault()
          addMutation.mutate()
        }}
      >
        <div className="flex flex-wrap items-end gap-3">
          <div className="flex flex-col gap-2">
            <Label htmlFor="watch-kind">Kind</Label>
            <Select value={kind} onValueChange={(v) => setKind(v as WatchKind)} disabled={addMutation.isPending}>
              <SelectTrigger id="watch-kind" className="w-40">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {KINDS.map((k) => (
                  <SelectItem key={k} value={k}>
                    {kindLabel(k)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <div className="flex min-w-64 flex-1 flex-col gap-2">
            <Label htmlFor="watch-mbid">MusicBrainz ID</Label>
            <Input
              id="watch-mbid"
              placeholder="2dca1fe0-c07b-4a83-b571-4a7c88803a13"
              value={mbid}
              onChange={(e) => setMbid(e.target.value)}
              aria-invalid={addError != null}
              disabled={addMutation.isPending}
            />
          </div>
          <Button type="submit" disabled={addMutation.isPending || !mbid.trim()}>
            {addMutation.isPending ? 'Adding…' : 'Add watch'}
          </Button>
        </div>
        {addError != null && (
          <p role="alert" className="text-sm text-destructive">
            {addError}
          </p>
        )}
        {addMutation.isSuccess && (
          <p className="text-sm text-muted-foreground">Added: {addMutation.data.name}</p>
        )}
      </form>
    </section>
  )
}

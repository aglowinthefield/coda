import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Loader2Icon } from 'lucide-react'
import { api, type WatchedLabel } from '@/api'
import { AddLabelDialog } from '@/components/add-label-dialog'
import { MessageRow, SkeletonRows, TableFrame } from '@/components/data-table-frame'
import { LibraryUnavailable } from '@/components/library-unavailable'
import { PageHeader } from '@/components/page-header'
import { Badge } from '@/components/ui/badge'
import { Checkbox } from '@/components/ui/checkbox'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'

const COLUMNS = 5
const HIDE_COMPLETE_KEY = 'coda.labels.hideComplete'

/** Everything the watch wants is owned; `total` of 0 is not complete, just empty. */
function isComplete(l: WatchedLabel) {
  return l.filtered.total > 0 && l.filtered.owned === l.filtered.total
}

/** Owned of what the watch wants, as a count and a thin bar. */
function OwnedCell({ label }: { label: WatchedLabel }) {
  const { owned, total } = label.filtered
  const pct = total ? (owned / total) * 100 : 0
  return (
    <div className="flex items-center gap-3">
      <span className="w-20 text-right tabular-nums">
        {owned} <span className="text-muted-foreground">/ {total}</span>
      </span>
      <span className="h-1.5 flex-1 overflow-hidden rounded-full bg-muted" aria-hidden="true">
        <span className="block h-full rounded-full bg-state-owned" style={{ width: `${pct}%` }} />
      </span>
    </div>
  )
}

function lastRun(label: WatchedLabel) {
  if (label.watch.discovering) {
    return (
      <span className="flex items-center gap-1.5">
        <Loader2Icon className="size-3.5 animate-spin" />
        Finding albums…
      </span>
    )
  }
  return label.watch.last_run_at ? new Date(label.watch.last_run_at).toLocaleString() : 'Not yet run'
}

export function Labels() {
  const labels = useQuery({
    queryKey: ['labels'],
    queryFn: api.labels,
    refetchInterval: (q) => (q.state.data?.labels.some((l) => l.watch.discovering) ? 2000 : false),
  })

  const [hideComplete, setHideComplete] = useState(() => localStorage.getItem(HIDE_COMPLETE_KEY) === '1')
  const setHide = (v: boolean) => {
    setHideComplete(v)
    localStorage.setItem(HIDE_COMPLETE_KEY, v ? '1' : '0')
  }
  const visible = labels.data?.labels.filter((l) => !(hideComplete && isComplete(l)))
  const hidden = (labels.data?.labels.length ?? 0) - (visible?.length ?? 0)

  return (
    <section className="mx-auto max-w-5xl">
      <PageHeader
        title="Labels"
        description="Labels you monitor. Counts cover the release types each one monitors."
        actions={<AddLabelDialog />}
      />
      {labels.data && <LibraryUnavailable available={labels.data.library_available} />}
      <label className="mb-3 flex w-fit items-center gap-2 text-sm">
        <Checkbox checked={hideComplete} onCheckedChange={(c) => setHide(c === true)} />
        Hide fully owned labels
        {hideComplete && hidden > 0 && <span className="text-muted-foreground">({hidden} hidden)</span>}
      </label>
      <TableFrame>
        <Table className="table-fixed">
          <TableHeader>
            <TableRow>
              <TableHead>Label</TableHead>
              <TableHead className="w-[30%]">Owned</TableHead>
              <TableHead className="w-20 text-right">Wanted</TableHead>
              <TableHead className="w-28 text-right">Release groups</TableHead>
              <TableHead className="w-48">Last checked</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {labels.isPending && <SkeletonRows columns={COLUMNS} />}
            {labels.isError && (
              <MessageRow columns={COLUMNS}>
                <span role="alert" className="text-destructive">{labels.error.message}</span>
              </MessageRow>
            )}
            {labels.data?.labels.length === 0 && (
              <MessageRow columns={COLUMNS}>No labels monitored yet. Add one to start.</MessageRow>
            )}
            {visible?.map((l) => (
              <TableRow key={l.watch.id}>
                <TableCell className="truncate font-medium">
                  <Link to="/label/$mbid" params={{ mbid: l.mbid }} className="hover:text-primary hover:underline underline-offset-4">
                    {l.name}
                  </Link>
                  {!l.watch.enabled && (
                    <Badge variant="outline" className="ml-2 text-state-paused">Paused</Badge>
                  )}
                </TableCell>
                <TableCell>
                  <OwnedCell label={l} />
                </TableCell>
                <TableCell className="text-right tabular-nums">{l.filtered.wanted}</TableCell>
                <TableCell className="text-right tabular-nums text-muted-foreground">{l.total_release_groups}</TableCell>
                <TableCell className="text-muted-foreground">{lastRun(l)}</TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </TableFrame>
    </section>
  )
}

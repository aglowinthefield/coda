import { LoaderCircleIcon, RotateCcwIcon } from 'lucide-react'
import type { Grab, Handoff } from '@/api'
import { AnsiText } from '@/components/ansi-text'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Progress } from '@/components/ui/progress'
import { useRetryHandoff } from '@/hooks/use-monitor'
import { formatBytes, relativeTime } from '@/lib/format'
import { cn } from '@/lib/utils'

/** Grab states (coda-core migration grab_lifecycle) as the UI labels them. */
const STATE: Record<string, { label: string; className: string }> = {
  pending: { label: 'Sending to slskd', className: 'text-state-searching' },
  enqueued: { label: 'Queued', className: 'text-state-grabbing border-state-grabbing/25 bg-state-grabbing/12' },
  downloading: { label: 'Downloading', className: 'text-state-grabbing border-state-grabbing/25 bg-state-grabbing/12' },
  downloaded: {
    label: 'Downloaded',
    className: 'text-state-handed-off border-state-handed-off/25 bg-state-handed-off/12',
  },
  complete: { label: 'Handed off', className: 'text-state-owned border-state-owned/25 bg-state-owned/12' },
  stalled: {
    label: 'Stalled',
    className: 'text-state-unavailable border-state-unavailable/25 bg-state-unavailable/12',
  },
  failed: { label: 'Failed', className: 'text-destructive border-destructive/30 bg-destructive/10' },
  cancelled: { label: 'Cancelled', className: 'text-muted-foreground' },
}

/** States in which the monitor still moves the grab; the page polls while any is. */
export const ACTIVE_GRAB = new Set(['pending', 'enqueued', 'downloading', 'downloaded'])

function HandoffLine({ handoff }: { handoff: Handoff }) {
  const retry = useRetryHandoff()
  const by = handoff.importer ?? 'the importer'
  if (handoff.outcome == null) {
    return (
      <p className="flex items-center gap-1.5 text-sm text-muted-foreground">
        <LoaderCircleIcon className="size-3.5 animate-spin" />
        Waiting for {by}
        {handoff.detail && <AnsiText>{`: ${handoff.detail}`}</AnsiText>}
      </p>
    )
  }
  if (handoff.outcome === 'accepted') {
    return (
      <p className="text-sm text-muted-foreground">
        {by} took it {handoff.finished_at && relativeTime(handoff.finished_at)}
        {handoff.external_id && <span className="ml-1 text-xs">(id {handoff.external_id})</span>}
      </p>
    )
  }
  return (
    <div className="flex flex-wrap items-center gap-2 text-sm">
      <span className="text-destructive">
        {by} refused it{handoff.detail && <AnsiText>{`: ${handoff.detail}`}</AnsiText>}
      </span>
      <Button variant="outline" size="sm" disabled={retry.isPending} onClick={() => retry.mutate(handoff.id)}>
        <RotateCcwIcon />
        Retry hand-off
      </Button>
    </div>
  )
}

/** A grab's state, progress, reason and hand-off, without the card around it. */
export function GrabDetail({ grab }: { grab: Grab }) {
  const state = STATE[grab.state] ?? { label: grab.state, className: '' }
  const pct = grab.bytes_total > 0 ? (grab.bytes_transferred / grab.bytes_total) * 100 : 0
  const moving = grab.state === 'enqueued' || grab.state === 'downloading'
  return (
    <>
      <div className="flex flex-wrap items-center gap-2 text-sm">
        <Badge variant="outline" className={state.className}>
          {state.label}
        </Badge>
        <span className="text-muted-foreground" title={new Date(grab.enqueued_at).toLocaleString()}>
          started {relativeTime(grab.enqueued_at)}
        </span>
        {grab.min_place_in_queue != null && moving && (
          <span className="text-muted-foreground tabular-nums">place {grab.min_place_in_queue} in queue</span>
        )}
      </div>
      {/* No total yet: slskd has listed no files for the batch. A batch that
          stays empty is a failed enqueue, which the monitor fails on its
          next pass, so this is never a lasting "0 B of 0 B". */}
      {moving && grab.bytes_total === 0 && (
        <p className="text-sm text-muted-foreground">Waiting for slskd to list the files</p>
      )}
      {moving && grab.bytes_total > 0 && (
        <div className="flex items-center gap-3">
          <Progress value={pct} className="flex-1" aria-label="Download progress" />
          <span className="shrink-0 text-xs text-muted-foreground tabular-nums">
            {formatBytes(grab.bytes_transferred)} of {formatBytes(grab.bytes_total)}
          </span>
        </div>
      )}
      {grab.reason && (
        <p
          className={cn(
            'text-sm',
            ['failed', 'stalled'].includes(grab.state) ? 'text-destructive' : 'text-muted-foreground',
          )}
        >
          {grab.reason}
        </p>
      )}
      {grab.dismissed_at && (
        <p className="text-xs text-muted-foreground">Dismissed from Activity {relativeTime(grab.dismissed_at)}</p>
      )}
      {grab.album_dir && (
        <p className="truncate text-xs text-muted-foreground" title={grab.album_dir}>
          {grab.album_dir}
        </p>
      )}
      {grab.handoff ? (
        <HandoffLine handoff={grab.handoff} />
      ) : (
        grab.state === 'downloaded' && (
          <p className="text-sm text-muted-foreground">
            Waiting for a hand-off: no importer is configured, or acquisition is paused.
          </p>
        )
      )}
    </>
  )
}

function GrabRow({ grab }: { grab: Grab }) {
  return (
    <li className="flex flex-col gap-2 rounded-lg border bg-card px-4 py-3">
      <GrabDetail grab={grab} />
    </li>
  )
}

/** Every download of this album, newest first. */
export function Grabs({ grabs }: { grabs: Grab[] }) {
  return (
    <ol className="flex flex-col gap-2">
      {grabs.map((g) => (
        <GrabRow key={g.id} grab={g} />
      ))}
    </ol>
  )
}

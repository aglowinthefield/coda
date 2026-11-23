import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { ChevronRightIcon, DownloadIcon, LoaderCircleIcon } from 'lucide-react'
import { api, type Candidate } from '@/api'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from '@/components/ui/dialog'
import { useGrab } from '@/hooks/use-monitor'
import { formatBytes, formatDuration } from '@/lib/format'
import { cn } from '@/lib/utils'
import { verdictOf } from './verdict'

/** Score components in the scorer's order, each with a fixed hue for the bar. */
const COMPONENT: Record<string, { label: string; color: string }> = {
  duration: { label: 'Track lengths', color: 'bg-chart-1' },
  track_count: { label: 'Track count', color: 'bg-chart-2' },
  format: { label: 'Format', color: 'bg-chart-3' },
  peer: { label: 'Peer', color: 'bg-chart-4' },
  title: { label: 'Title', color: 'bg-chart-5' },
  negative_tokens: { label: 'Penalty words', color: 'bg-destructive' },
}

/** Soulseek paths are `\`-separated; the last two segments name the folder. */
function folderName(remote: string) {
  const parts = remote.split(/[\\/]/).filter(Boolean)
  return parts.slice(-2).join(' / ')
}

function fileName(path: string) {
  return path.split(/[\\/]/).pop() ?? path
}

function signed(n: number) {
  if (Math.abs(n) < 0.005) return '0.00'
  return `${n > 0 ? '+' : '−'}${Math.abs(n).toFixed(2)}`
}

function humanCode(code: string) {
  return code.replace(/^negative_token_/, 'penalty: ').replace(/_/g, ' ')
}

/**
 * The score as one bar: each component's contribution (value × weight) in its
 * own hue, out of a possible 1.00. Penalty words are listed in the reasons
 * rather than drawn, since they subtract.
 */
function ScoreBar({ candidate }: { candidate: Candidate }) {
  const parts = candidate.components.filter((c) => c.name !== 'negative_tokens' && c.value * c.weight > 0)
  return (
    <div className="flex h-1.5 w-full overflow-hidden rounded-full bg-muted" aria-hidden="true">
      {parts.map((c) => (
        <span
          key={c.name}
          className={cn('h-full', COMPONENT[c.name]?.color ?? 'bg-muted-foreground')}
          style={{ width: `${Math.min(100, c.value * c.weight * 100)}%` }}
        />
      ))}
    </div>
  )
}

function Breakdown({ candidate }: { candidate: Candidate }) {
  return (
    <table className="w-full self-start text-xs">
      <thead className="text-muted-foreground">
        <tr>
          <th className="pb-1 text-left font-medium">Component</th>
          <th className="pb-1 text-right font-medium">Match</th>
          <th className="pb-1 text-right font-medium">Weight</th>
          <th className="pb-1 text-right font-medium">Adds</th>
        </tr>
      </thead>
      <tbody className="tabular-nums">
        {candidate.components.map((c) => {
          const meta = COMPONENT[c.name]
          const penalty = c.name === 'negative_tokens'
          return (
            <tr key={c.name}>
              <td className="py-0.5">
                <span className="flex items-center gap-1.5">
                  <span
                    aria-hidden="true"
                    className={cn('size-2 rounded-[2px]', meta?.color ?? 'bg-muted-foreground')}
                  />
                  {meta?.label ?? c.name}
                </span>
              </td>
              {c.status === 'insufficient_data' ? (
                <td colSpan={3} className="py-0.5 text-right text-muted-foreground">
                  no data, weight moved to the rest
                </td>
              ) : (
                <>
                  <td className="py-0.5 text-right">{penalty ? '' : `${Math.round(c.value * 100)}%`}</td>
                  <td className="py-0.5 text-right text-muted-foreground">{penalty ? '' : c.weight.toFixed(2)}</td>
                  <td className={cn('py-0.5 text-right', c.value * c.weight < -0.005 && 'text-destructive')}>
                    {signed(c.value * c.weight)}
                  </td>
                </>
              )}
            </tr>
          )
        })}
      </tbody>
    </table>
  )
}

function Files({ candidate }: { candidate: Candidate }) {
  const match = new Map(candidate.track_matches.filter((m) => m.filename).map((m) => [m.filename!, m]))
  return (
    <ul className="flex flex-col text-xs">
      {candidate.files.map((f) => {
        const m = match.get(f.filename)
        return (
          <li key={f.filename} className="flex items-baseline gap-3 border-b border-border/60 py-1 last:border-0">
            <span className="w-10 shrink-0 text-right text-muted-foreground tabular-nums">
              {m ? `${m.medium}.${m.position}` : ''}
            </span>
            <span className="min-w-0 flex-1 truncate" title={f.filename}>
              {fileName(f.filename)}
            </span>
            <span className="shrink-0 text-muted-foreground tabular-nums">
              {f.length != null ? formatDuration(f.length * 1000) : ''}
              {m?.delta_s != null && (
                <span className={cn('ml-2', Math.abs(m.delta_s) > 5 && 'text-destructive')}>
                  {m.delta_s >= 0 ? '+' : '−'}
                  {Math.abs(m.delta_s).toFixed(1)}s
                </span>
              )}
            </span>
            <span className="w-16 shrink-0 text-right text-muted-foreground tabular-nums">{formatBytes(f.size)}</span>
          </li>
        )
      })}
    </ul>
  )
}

/**
 * Grabbing downloads from a stranger, so it asks first and says what will
 * happen. The server re-checks beets before it enqueues anything.
 */
function GrabButton({ candidate, size }: { candidate: Candidate; size: number }) {
  const [open, setOpen] = useState(false)
  const grab = useGrab()
  const rejected = candidate.verdict === 'rejected'
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger asChild>
        <Button variant={rejected ? 'ghost' : 'outline'} size="sm" disabled={grab.isPending}>
          {grab.isPending ? <LoaderCircleIcon className="animate-spin" /> : <DownloadIcon />}
          Grab
        </Button>
      </DialogTrigger>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Grab this folder?</DialogTitle>
          <DialogDescription>
            slskd downloads {candidate.files.length} files ({formatBytes(size)}) from {candidate.username}. When every
            file is in, coda hands the folder to the configured importer.
          </DialogDescription>
        </DialogHeader>
        <p className="truncate text-sm" title={candidate.remote_folder}>
          {folderName(candidate.remote_folder)}
        </p>
        {rejected && (
          <p className="text-sm text-destructive">
            The scorer rejected this folder:{' '}
            {candidate.reasons
              .filter((r) => r.delta < 0)
              .map((r) => r.detail)
              .join('; ') || 'see the reasons'}
            .
          </p>
        )}
        <DialogFooter>
          <DialogClose asChild>
            <Button variant="outline">Cancel</Button>
          </DialogClose>
          <Button
            onClick={() => grab.mutate(candidate.id, { onSettled: () => setOpen(false) })}
            disabled={grab.isPending}
          >
            {grab.isPending && <LoaderCircleIcon className="animate-spin" />}
            Grab
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

/**
 * One scored Soulseek folder. Reasons are always visible: they are why coda
 * took or skipped it. The component table and file list open on demand.
 */
export function CandidateCard({
  candidate,
  rank,
  grabbable = false,
}: {
  candidate: Candidate
  rank: number
  /** The album can take a grab now (no download running, not owned). */
  grabbable?: boolean
}) {
  const [open, setOpen] = useState(false)
  const floor = useQuery({ queryKey: ['auto-grab-floor'], queryFn: api.autoGrabFloor })
  // Scores stop at 1, so a floor above that means nothing is auto-grabbed, not that this match is poor.
  const autoGrabOff = (floor.data?.auto_grab_floor ?? 0) > 1
  const verdict =
    candidate.verdict === 'below_floor' && autoGrabOff
      ? { ...verdictOf('below_floor'), label: 'Auto-grab off' }
      : verdictOf(candidate.verdict)
  const rejected = candidate.verdict === 'rejected'
  const size = candidate.files.reduce((s, f) => s + f.size, 0)
  const exts = [...new Set(candidate.files.map((f) => f.filename.split('.').pop()?.toUpperCase()).filter(Boolean))]

  return (
    <li className="rounded-lg border bg-card">
      <div className="flex gap-4 px-4 pt-3">
        <div className="w-14 shrink-0 text-right">
          <div className="text-xs text-muted-foreground tabular-nums">#{rank}</div>
          <div
            className={cn(
              'font-heading text-2xl font-semibold tabular-nums',
              rejected && 'text-muted-foreground line-through decoration-1',
            )}
          >
            {candidate.score.toFixed(2)}
          </div>
        </div>
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant="outline" className={verdict.className}>
              {verdict.label}
            </Badge>
            <span className="truncate font-medium" title={candidate.remote_folder}>
              {folderName(candidate.remote_folder)}
            </span>
            {grabbable && candidate.verdict !== 'superseded' && (
              <span className="ml-auto">
                <GrabButton candidate={candidate} size={size} />
              </span>
            )}
          </div>
          <div className="mt-0.5 text-xs text-muted-foreground">
            from {candidate.username}, {candidate.files.length} files, {exts.join('/')}, {formatBytes(size)}
          </div>
          <div className="mt-2">
            <ScoreBar candidate={candidate} />
          </div>
          <ul className="mt-2 flex flex-col gap-0.5 text-sm">
            {candidate.reasons.map((r, i) => (
              <li key={`${r.code}-${i}`} className="flex items-baseline gap-3">
                <span
                  className={cn(
                    'w-12 shrink-0 text-right text-xs tabular-nums',
                    r.delta > 0.005
                      ? 'text-state-owned'
                      : r.delta < -0.005
                        ? 'text-destructive'
                        : 'text-muted-foreground',
                  )}
                >
                  {signed(r.delta)}
                </span>
                <span className="min-w-0">
                  {r.detail}
                  <span className="ml-2 text-xs text-muted-foreground/70">{humanCode(r.code)}</span>
                </span>
              </li>
            ))}
          </ul>
        </div>
      </div>
      <Collapsible open={open} onOpenChange={setOpen}>
        <CollapsibleTrigger className="mt-2 flex w-full items-center gap-1 border-t px-4 py-1.5 text-xs text-muted-foreground hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">
          <ChevronRightIcon className={cn('size-3.5 transition-transform', open && 'rotate-90')} />
          Score breakdown and files
        </CollapsibleTrigger>
        <CollapsibleContent className="grid gap-6 border-t px-4 py-3 md:grid-cols-[minmax(0,18rem)_1fr]">
          <Breakdown candidate={candidate} />
          <Files candidate={candidate} />
        </CollapsibleContent>
      </Collapsible>
    </li>
  )
}

import { useState } from 'react'
import { ChevronRightIcon, LoaderCircleIcon } from 'lucide-react'
import type { Attempt } from '@/api'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible'
import { plural, relativeTime } from '@/lib/format'
import { cn } from '@/lib/utils'
import { CandidateCard } from './candidate-card'
import { verdictOf } from './verdict'

const OUTCOME: Record<string, { label: string; className: string }> = {
  grabbed: { label: 'Grabbed', className: 'text-state-owned border-state-owned/25 bg-state-owned/12' },
  candidates: {
    label: 'Candidates found',
    className: 'text-state-candidates border-state-candidates/25 bg-state-candidates/12',
  },
  no_results: { label: 'No results', className: 'text-muted-foreground' },
  all_rejected: {
    label: 'All rejected',
    className: 'text-state-unavailable border-state-unavailable/25 bg-state-unavailable/12',
  },
  error: { label: 'Error', className: 'text-destructive border-destructive/30 bg-destructive/10' },
}

/** Rejected folders are most of any search; show the best few, the rest on request. */
const FIRST_CANDIDATES = 8

function verdictCounts(a: Attempt) {
  const n = new Map<string, number>()
  for (const c of a.candidates) n.set(c.verdict, (n.get(c.verdict) ?? 0) + 1)
  return [...n.entries()].map(([v, k]) => `${k} ${verdictOf(v).label.toLowerCase()}`).join(', ')
}

function AttemptBlock({
  attempt,
  defaultOpen,
  grabbable,
}: {
  attempt: Attempt
  defaultOpen: boolean
  grabbable: boolean
}) {
  const [open, setOpen] = useState(defaultOpen)
  const [all, setAll] = useState(false)
  const outcome = attempt.outcome ? OUTCOME[attempt.outcome] : null
  const shown = all ? attempt.candidates : attempt.candidates.slice(0, FIRST_CANDIDATES)

  return (
    <Collapsible open={open} onOpenChange={setOpen} className="rounded-xl border bg-muted/20">
      <CollapsibleTrigger className="flex w-full flex-wrap items-center gap-x-3 gap-y-1 px-4 py-3 text-left text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-xl">
        <ChevronRightIcon
          className={cn('size-4 shrink-0 text-muted-foreground transition-transform', open && 'rotate-90')}
        />
        {attempt.outcome == null ? (
          <Badge variant="outline" className="text-state-searching">
            <LoaderCircleIcon className="animate-spin" />
            Running
          </Badge>
        ) : (
          <Badge variant="outline" className={outcome?.className}>
            {outcome?.label ?? attempt.outcome}
          </Badge>
        )}
        <span className="font-medium" title={new Date(attempt.started_at).toLocaleString()}>
          {relativeTime(attempt.started_at)}
        </span>
        <span className="text-muted-foreground">
          {plural(attempt.queries.length, 'query', 'queries')}, {plural(attempt.response_count ?? 0, 'response')},{' '}
          {plural(attempt.candidates.length, 'folder')} scored
          {attempt.candidates.length > 0 && ` (${verdictCounts(attempt)})`}
        </span>
      </CollapsibleTrigger>
      <CollapsibleContent className="border-t px-4 pt-3 pb-4">
        {attempt.reason && <p className="mb-3 text-sm">{attempt.reason}</p>}
        <div className="mb-4">
          <p className="mb-1 text-xs font-medium text-muted-foreground">Queries, in the order sent</p>
          <ol className="flex flex-wrap gap-1.5">
            {attempt.queries.map((q, i) => (
              <li key={`${q}-${i}`} className="rounded-md border bg-background px-2 py-0.5 text-sm">
                <span className="mr-1.5 text-xs text-muted-foreground tabular-nums">{i + 1}</span>
                {q}
              </li>
            ))}
          </ol>
        </div>
        {attempt.candidates.length === 0 ? (
          <p className="text-sm text-muted-foreground">
            {attempt.outcome == null ? 'Waiting for Soulseek responses.' : 'No folder with audio came back.'}
          </p>
        ) : (
          <>
            <ol className="flex flex-col gap-2">
              {shown.map((c, i) => (
                <CandidateCard key={c.id} candidate={c} rank={i + 1} grabbable={grabbable} />
              ))}
            </ol>
            {attempt.candidates.length > FIRST_CANDIDATES && (
              <Button variant="ghost" size="sm" className="mt-2" onClick={() => setAll((v) => !v)}>
                {all ? 'Show the top ' + FIRST_CANDIDATES : `Show all ${attempt.candidates.length} folders`}
              </Button>
            )}
          </>
        )}
      </CollapsibleContent>
    </Collapsible>
  )
}

/**
 * Search attempts, newest first; only the newest starts open. Grab buttons
 * show on the newest attempt's folders only: older lists are stale.
 */
export function Attempts({ attempts, grabbable = false }: { attempts: Attempt[]; grabbable?: boolean }) {
  return (
    <div className="flex flex-col gap-3">
      {attempts.map((a, i) => (
        <AttemptBlock
          key={a.id}
          attempt={a}
          defaultOpen={i === 0}
          grabbable={grabbable && i === 0 && a.outcome != null}
        />
      ))}
    </div>
  )
}

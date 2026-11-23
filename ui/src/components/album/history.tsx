import type { History } from '@/api'
import { StatusBadge } from '@/components/status-badge'
import { relativeTime } from '@/lib/format'

/** State transitions, newest first, as a vertical timeline. */
export function HistoryTimeline({ history }: { history: History[] }) {
  return (
    <ol className="relative ml-1.5 border-l pl-5">
      {history.map((h, i) => (
        <li key={`${h.at}-${i}`} className="relative pb-4 last:pb-0">
          <span
            aria-hidden="true"
            className="absolute top-1.5 -left-[25px] size-2 rounded-full bg-border ring-4 ring-background"
          />
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <StatusBadge state={h.to_state} />
            <span className="text-muted-foreground" title={new Date(h.at).toLocaleString()}>
              {relativeTime(h.at)}
            </span>
            <span className="text-xs text-muted-foreground/70">by {h.actor}</span>
          </div>
          {h.reason && <p className="mt-1 text-sm text-muted-foreground">{h.reason}</p>}
        </li>
      ))}
    </ol>
  )
}

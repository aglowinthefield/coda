import { Badge } from '@/components/ui/badge'
import { cn } from '@/lib/utils'
import type { WantedState } from '@/api'
import { WANTED_STATE_LABEL } from '@/lib/wanted-state'

/*
 * One hue per wanted state, defined as --state-* tokens in index.css so both
 * themes stay legible. Class strings are spelled out in full because Tailwind
 * only generates classes it can find literally in source.
 */
const STATE_STYLE: Record<WantedState, string> = {
  wanted: 'text-state-wanted bg-state-wanted/12 border-state-wanted/25',
  searching: 'text-state-searching bg-state-searching/12 border-state-searching/25',
  candidates: 'text-state-candidates bg-state-candidates/12 border-state-candidates/25',
  grabbing: 'text-state-grabbing bg-state-grabbing/12 border-state-grabbing/25',
  handed_off: 'text-state-handed-off bg-state-handed-off/12 border-state-handed-off/25',
  owned: 'text-state-owned bg-state-owned/12 border-state-owned/25',
  unavailable: 'text-state-unavailable bg-state-unavailable/12 border-state-unavailable/25',
  paused: 'text-state-paused bg-state-paused/12 border-state-paused/25',
}

const DOT_STYLE: Record<WantedState, string> = {
  wanted: 'bg-state-wanted',
  searching: 'bg-state-searching',
  candidates: 'bg-state-candidates',
  grabbing: 'bg-state-grabbing',
  handed_off: 'bg-state-handed-off',
  owned: 'bg-state-owned',
  unavailable: 'bg-state-unavailable',
  paused: 'bg-state-paused',
}

/** Badge for a wanted-item state; unknown states fall back to a neutral badge. */
export function StatusBadge({ state, className }: { state: string; className?: string }) {
  const style = STATE_STYLE[state as WantedState]
  return (
    <Badge variant="outline" className={cn(style, className)}>
      {WANTED_STATE_LABEL[state as WantedState] ?? state.replace(/_/g, ' ')}
    </Badge>
  )
}

/** Bare colour dot for compact contexts such as tab labels. */
export function StatusDot({ state, className }: { state: WantedState; className?: string }) {
  return <span aria-hidden="true" className={cn('size-1.5 shrink-0 rounded-full', DOT_STYLE[state], className)} />
}

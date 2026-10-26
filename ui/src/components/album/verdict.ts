/** Scorer verdicts (coda-slskd score.rs `Verdict`) as the UI labels them. */
const VERDICT: Record<string, { label: string; className: string }> = {
  auto_grab: { label: 'Auto-grab', className: 'text-state-owned bg-state-owned/12 border-state-owned/25' },
  below_floor: { label: 'Below floor', className: 'text-state-searching bg-state-searching/12 border-state-searching/25' },
  rejected: { label: 'Rejected', className: 'text-state-unavailable bg-state-unavailable/12 border-state-unavailable/25' },
}

export function verdictOf(v: string) {
  return VERDICT[v] ?? { label: v.replace(/_/g, ' '), className: '' }
}

import type { WantedState } from '@/api'

/** Lifecycle order, as in docs/plan.md §Stage 2. */
export const WANTED_STATES: WantedState[] = [
  'wanted',
  'searching',
  'candidates',
  'grabbing',
  'handed_off',
  'owned',
  'unavailable',
  'paused',
]

export const WANTED_STATE_LABEL: Record<WantedState, string> = {
  wanted: 'Wanted',
  searching: 'Searching',
  candidates: 'Candidates',
  grabbing: 'Grabbing',
  handed_off: 'Handed off',
  owned: 'Owned',
  unavailable: 'Unavailable',
  paused: 'Paused',
}

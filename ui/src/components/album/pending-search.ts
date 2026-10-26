import type { Album } from '@/api'

/** A ladder of slskd searches takes a minute or two; past this, stop polling. */
export const GIVE_UP_MS = 5 * 60_000

/**
 * The endpoint only queues a job, so "done" is seen on the album itself: an
 * attempt newer than the one shown at click time, with an outcome. Until
 * then the album query polls every 3 s and the button spins.
 */
export interface PendingSearch {
  baseline: number
  since: number
}

export function searchFinished(album: Album, pending: PendingSearch) {
  const latest = album.attempts[0]
  return latest != null && latest.id > pending.baseline && latest.outcome != null
}

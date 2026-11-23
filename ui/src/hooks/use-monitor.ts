import { useMutation, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import { api, type WatchFilters } from '@/api'

/*
 * Monitor toggles change counts on several pages at once (artist completeness,
 * library monitored markers, wanted tabs, watch counts), so every mutation
 * invalidates all of them rather than patching caches by hand.
 */
function invalidateMonitoring(qc: QueryClient) {
  for (const key of [
    'artist',
    'label',
    'labels',
    'label-search',
    'album',
    'wanted',
    'watches',
    'library-artists',
    'artist-search',
    'activity',
  ]) {
    void qc.invalidateQueries({ queryKey: [key] })
  }
}

/** The API prefixes errors with the status; the reason is what reads well in a toast. */
function reason(e: Error) {
  return e.message.replace(/^\d{3}: /, '')
}

export interface AlbumMonitorInput {
  rgMbid: string
  title: string
  wantedId?: number | null
  monitor: boolean
}

/**
 * Monitor: re-wants a paused row, else adds one (POST is idempotent).
 * Unmonitor: pauses the row, which keeps its history and attempts.
 */
export function useAlbumMonitor() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async ({ rgMbid, wantedId, monitor }: AlbumMonitorInput) => {
      if (!monitor) {
        if (wantedId == null) throw new Error('not monitored')
        await api.setMonitor(wantedId, 'paused')
        return 'Unmonitored'
      }
      if (wantedId != null) {
        await api.setMonitor(wantedId, 'wanted')
        return 'Monitoring'
      }
      const added = await api.addWanted(rgMbid)
      return added.id == null ? `Not added: ${added.reason}` : 'Monitoring'
    },
    onSuccess: (msg, { title }) => toast.success(`${msg}: ${title}`),
    onError: (e: Error, { title }) => toast.error(`${title}: ${reason(e)}`),
    onSettled: () => invalidateMonitoring(qc),
  })
}

export interface WatchMonitorInput {
  kind: 'artist' | 'label'
  mbid: string
  name: string
  /** Set to unmonitor. */
  watchId?: number | null
  /**
   * The whole filter to store when monitoring. Send every key: discovery
   * reads a missing `excluded_secondary` as "exclude nothing", not as the
   * default (Compilation, Live, Remix, DJ-mix).
   */
  filters?: WatchFilters
}

/**
 * Monitoring posts an artist or label watch with the chosen types; posting
 * again with other types replaces the filter. Unmonitoring deletes the
 * watch; albums it already queued stay wanted.
 */
export function useWatchMonitor() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: async ({ kind, mbid, watchId, filters }: WatchMonitorInput) => {
      if (watchId != null && filters == null) {
        await api.deleteWatch(watchId)
        return 'Stopped monitoring'
      }
      await api.addWatch(kind, mbid, filters)
      return watchId != null ? 'Updated monitored types for' : 'Monitoring'
    },
    onSuccess: (msg, { name }) => toast.success(`${msg} ${name}`),
    onError: (e: Error, { name }) => toast.error(`${name}: ${reason(e)}`),
    onSettled: () => invalidateMonitoring(qc),
  })
}

export function useSearchNow() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (wantedId: number) => api.searchNow(wantedId),
    onError: (e: Error) => toast.error(`Search not started: ${reason(e)}`),
    onSettled: () => void qc.invalidateQueries({ queryKey: ['album'] }),
  })
}

/** Grab a candidate; the result toasts and the album page refetches. */
export function useGrab() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (candidateId: number) => api.grab(candidateId),
    onSuccess: (r) => {
      if (r.outcome === 'enqueued') toast.success('Sent to slskd')
      else if (r.outcome === 'pending') toast.warning(`Waiting to send: ${r.reason}`)
      else if (r.outcome === 'owned') toast.info(r.reason ?? 'Already in the library')
      else toast.error(`Grab failed: ${r.reason}`)
    },
    onError: (e: Error) => toast.error(`Not grabbed: ${reason(e)}`),
    onSettled: () => invalidateMonitoring(qc),
  })
}

export function useRetryHandoff() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (handoffId: number) => api.retryHandoff(handoffId),
    onSuccess: () => toast.info('Hand-off queued; the importer is called within 15 s'),
    onError: (e: Error) => toast.error(`Not retried: ${reason(e)}`),
    onSettled: () => {
      void qc.invalidateQueries({ queryKey: ['album'] })
      void qc.invalidateQueries({ queryKey: ['activity'] })
    },
  })
}

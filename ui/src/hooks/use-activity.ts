import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import { api } from '@/api'

/**
 * GET /api/activity, shared by the page and the sidebar count. Polls every
 * 3 s while anything is downloading (the monitor updates progress about that
 * often) and every 30 s otherwise, so a grab started elsewhere shows up.
 */
export function useActivity() {
  return useQuery({
    queryKey: ['activity'],
    queryFn: api.activity,
    refetchInterval: (q) => ((q.state.data?.downloading.length ?? 0) > 0 ? 3_000 : 30_000),
    throwOnError: false,
  })
}

/** Clear a stalled or failed grab from "Needs attention". */
export function useDismissGrab() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (grabId: number) => api.dismissGrab(grabId),
    onError: (e: Error) => toast.error(`Not dismissed: ${e.message.replace(/^\d{3}: /, '')}`),
    onSettled: () => {
      void qc.invalidateQueries({ queryKey: ['activity'] })
      void qc.invalidateQueries({ queryKey: ['album'] })
    },
  })
}

import { useQuery } from '@tanstack/react-query'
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

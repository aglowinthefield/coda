import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import { api, type BulkTab, type DeletedFolders, type DuplicateAction, type ImportTab } from '@/api'

/** GET /api/imports for one tab and page. Refreshes every 30 s so an import that lands shows up. */
export function useImports(tab: ImportTab, page: number) {
  return useQuery({
    queryKey: ['imports', tab, page],
    queryFn: () => api.imports(tab, page),
    // Rows from before a failure offer to delete folders coda may no longer be
    // able to read, so show the failure at once and carry no rows past it.
    retry: false,
    placeholderData: (previous, query) => (query?.state.status === 'error' ? undefined : previous),
    refetchInterval: 30_000,
    throwOnError: false,
  })
}

const message = (e: Error) => e.message.replace(/^\d{3}: /, '')

function useInvalidate() {
  const qc = useQueryClient()
  return () => {
    void qc.invalidateQueries({ queryKey: ['imports'] })
    void qc.invalidateQueries({ queryKey: ['activity'] })
    void qc.invalidateQueries({ queryKey: ['album'] })
  }
}

/** Queue a hand-off again, as `releaseMbid` when given, answering a duplicate when asked. */
export function useImportAs() {
  const invalidate = useInvalidate()
  return useMutation({
    mutationFn: ({
      handoffId,
      releaseMbid,
      duplicateAction,
    }: {
      handoffId: number
      releaseMbid?: string
      duplicateAction?: DuplicateAction
    }) => api.retryHandoff(handoffId, releaseMbid, duplicateAction),
    onSuccess: () => toast.success('Queued for import'),
    onError: (e: Error) => toast.error(`Not queued: ${message(e)}`),
    onSettled: invalidate,
  })
}

function reportDeleted(out: DeletedFolders) {
  if (out.failed.length === 0) return
  toast.error(`${out.failed.length} not deleted: ${out.failed[0]}`)
}

export function useDeleteFolder() {
  const invalidate = useInvalidate()
  return useMutation({
    mutationFn: (handoffId: number) => api.deleteImportFolder(handoffId),
    onSuccess: reportDeleted,
    onError: (e: Error) => toast.error(`Not deleted: ${message(e)}`),
    onSettled: invalidate,
  })
}

/** Delete every folder in a tab: leftovers, or incomplete downloads. */
export function useDeleteTab() {
  const invalidate = useInvalidate()
  return useMutation({
    mutationFn: (tab: BulkTab) => api.deleteTabFolders(tab),
    onSuccess: (out) => {
      if (out.deleted > 0) toast.success(`Deleted ${out.deleted.toLocaleString()} folders`)
      reportDeleted(out)
    },
    onError: (e: Error) => toast.error(`Not deleted: ${message(e)}`),
    onSettled: invalidate,
  })
}

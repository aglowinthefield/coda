import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { api } from '../api'

const KINDS = ['label', 'series', 'artist', 'release_group'] as const
type WatchKind = (typeof KINDS)[number]

function kindLabel(kind: string) {
  return kind === 'release_group' ? 'Release group' : kind.charAt(0).toUpperCase() + kind.slice(1)
}

function displayLastRun(value: string | null | undefined) {
  return value ? new Date(value).toLocaleString() : 'Not yet run'
}

export function Watches() {
  const queryClient = useQueryClient()
  const watches = useQuery({ queryKey: ['watches'], queryFn: api.watches })

  const [kind, setKind] = useState<WatchKind>('label')
  const [mbid, setMbid] = useState('')
  const [addError, setAddError] = useState<string | null>(null)
  const [pendingDelete, setPendingDelete] = useState<number | null>(null)

  const addMutation = useMutation({
    mutationFn: () => api.addWatch(kind, mbid.trim()),
    onSuccess: () => {
      setMbid('')
      setAddError(null)
      void queryClient.invalidateQueries({ queryKey: ['watches'] })
    },
    onError: (e: Error) => setAddError(e.message),
  })

  const deleteMutation = useMutation({
    mutationFn: (id: number) => api.deleteWatch(id),
    onSuccess: () => {
      setPendingDelete(null)
      void queryClient.invalidateQueries({ queryKey: ['watches'] })
    },
    onError: () => setPendingDelete(null),
  })

  if (watches.isPending) return <p>Loading watches…</p>
  if (watches.isError) return <p role="alert">{watches.error.message}</p>

  return (
    <section className="mx-auto max-w-4xl">
      <h1 className="mb-1 text-2xl font-semibold">Watches</h1>
      <p className="mb-6" style={{ color: 'var(--text-muted)' }}>
        Discovery sources and the wanted releases each has produced.
      </p>

      <div className="overflow-hidden rounded-lg border" style={{ borderColor: 'var(--border)' }}>
        <table className="w-full text-left text-sm">
          <thead style={{ background: 'var(--bg-subtle)', color: 'var(--text-muted)' }}>
            <tr>
              <th className="px-4 py-3 font-medium">Watch</th>
              <th className="px-4 py-3 font-medium">Kind</th>
              <th className="px-4 py-3 text-right font-medium">Wanted</th>
              <th className="px-4 py-3 font-medium">Last run</th>
              <th className="px-4 py-3 font-medium"></th>
            </tr>
          </thead>
          <tbody>
            {watches.data.map((watch) => (
              <tr key={watch.id} className="border-t" style={{ borderColor: 'var(--border)' }}>
                <td className="px-4 py-3 font-medium">
                  {watch.name}
                  {!watch.enabled && (
                    <span className="ml-2 text-xs" style={{ color: 'var(--text-muted)' }}>
                      Paused
                    </span>
                  )}
                </td>
                <td className="px-4 py-3 capitalize" style={{ color: 'var(--text-muted)' }}>
                  {watch.kind.replace('_', ' ')}
                </td>
                <td className="px-4 py-3 text-right tabular-nums">{watch.wanted_count}</td>
                <td className="px-4 py-3" style={{ color: 'var(--text-muted)' }}>
                  {displayLastRun(watch.last_run_at)}
                </td>
                <td className="px-4 py-3 text-right">
                  {pendingDelete === watch.id ? (
                    <span className="inline-flex gap-2">
                      <button
                        className="text-xs"
                        style={{ color: 'var(--text-muted)' }}
                        onClick={() => setPendingDelete(null)}
                      >
                        Cancel
                      </button>
                      <button
                        className="text-xs text-red-500"
                        disabled={deleteMutation.isPending}
                        onClick={() => deleteMutation.mutate(watch.id)}
                      >
                        Confirm
                      </button>
                    </span>
                  ) : (
                    <button
                      className="text-xs"
                      style={{ color: 'var(--text-muted)' }}
                      disabled={deleteMutation.isPending}
                      onClick={() => setPendingDelete(watch.id)}
                    >
                      Remove
                    </button>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
        {watches.data.length === 0 && (
          <p className="p-4" style={{ color: 'var(--text-muted)' }}>
            No watches yet.
          </p>
        )}
      </div>

      <h2 className="mt-8 mb-3 text-lg font-semibold">Add watch</h2>
      <form
        className="flex flex-col gap-3"
        onSubmit={(e) => {
          e.preventDefault()
          addMutation.mutate()
        }}
      >
        <div className="flex gap-3">
          <select
            className="rounded border px-3 py-2 text-sm"
            style={{ borderColor: 'var(--border)', background: 'var(--bg-subtle)' }}
            value={kind}
            onChange={(e) => setKind(e.target.value as WatchKind)}
            disabled={addMutation.isPending}
          >
            {KINDS.map((k) => (
              <option key={k} value={k}>
                {kindLabel(k)}
              </option>
            ))}
          </select>
          <input
            type="text"
            className="flex-1 rounded border px-3 py-2 text-sm"
            style={{ borderColor: 'var(--border)', background: 'var(--bg-subtle)' }}
            placeholder="MusicBrainz ID (e.g. 2dca1fe0-c07b-4a83-b571-4a7c88803a13)"
            value={mbid}
            onChange={(e) => setMbid(e.target.value)}
            disabled={addMutation.isPending}
          />
          <button
            type="submit"
            className="rounded border px-4 py-2 text-sm font-medium"
            style={{ borderColor: 'var(--border)' }}
            disabled={addMutation.isPending || !mbid.trim()}
          >
            {addMutation.isPending ? 'Adding…' : 'Add'}
          </button>
        </div>
        {addError != null && (
          <p role="alert" className="text-sm text-red-500">
            {addError}
          </p>
        )}
        {addMutation.isSuccess && (
          <p className="text-sm" style={{ color: 'var(--text-muted)' }}>
            Added: {addMutation.data.name}
          </p>
        )}
      </form>
    </section>
  )
}

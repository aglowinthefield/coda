import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { api, type WantedState } from '../api'

const states: WantedState[] = [
  'wanted',
  'searching',
  'candidates',
  'grabbing',
  'handed_off',
  'owned',
  'unavailable',
  'paused',
]

export function Wanted() {
  const [state, setState] = useState<WantedState>('wanted')
  const wanted = useQuery({
    queryKey: ['wanted', state],
    queryFn: () => api.wanted(state),
  })

  return (
    <section className="mx-auto max-w-5xl">
      <h1 className="mb-1 text-2xl font-semibold">Wanted</h1>
      <p className="mb-6" style={{ color: 'var(--text-muted)' }}>
        Release-group metadata is hydrated from MusicBrainz when this list is read.
      </p>
      <label className="mb-4 flex items-center gap-2 text-sm">
        State
        <select
          value={state}
          onChange={(event) => setState(event.target.value as WantedState)}
          className="rounded border px-2 py-1"
          style={{ borderColor: 'var(--border)', background: 'var(--bg)', color: 'var(--text)' }}
        >
          {states.map((option) => <option key={option} value={option}>{option.replace('_', ' ')}</option>)}
        </select>
      </label>
      {wanted.isPending && <p>Loading wanted releases…</p>}
      {wanted.isError && <p role="alert">{wanted.error.message}</p>}
      {wanted.data && (
        <div className="overflow-hidden rounded-lg border" style={{ borderColor: 'var(--border)' }}>
          <table className="w-full text-left text-sm">
            <thead style={{ background: 'var(--bg-subtle)', color: 'var(--text-muted)' }}>
              <tr>
                <th className="px-4 py-3 font-medium">Release group</th>
                <th className="px-4 py-3 font-medium">Type</th>
                <th className="px-4 py-3 font-medium">Added</th>
                <th className="px-4 py-3 font-medium">Source</th>
              </tr>
            </thead>
            <tbody>
              {wanted.data.map((item) => (
                <tr key={item.id} className="border-t" style={{ borderColor: 'var(--border)' }}>
                  <td className="px-4 py-3">
                    <div className="font-medium">{item.title ?? item.rg_mbid}</div>
                    {item.artist && <div style={{ color: 'var(--text-muted)' }}>{item.artist}{item.first_year ? ` · ${item.first_year}` : ''}</div>}
                  </td>
                  <td className="px-4 py-3" style={{ color: 'var(--text-muted)' }}>{item.primary_type ?? 'Unknown'}</td>
                  <td className="px-4 py-3" style={{ color: 'var(--text-muted)' }}>{new Date(item.added_at).toLocaleDateString()}</td>
                  <td className="px-4 py-3 capitalize" style={{ color: 'var(--text-muted)' }}>{item.source}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {wanted.data.length === 0 && <p className="p-4" style={{ color: 'var(--text-muted)' }}>No releases in this state.</p>}
        </div>
      )}
    </section>
  )
}

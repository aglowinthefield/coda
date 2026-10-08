import { useQuery } from '@tanstack/react-query'
import { api } from '../api'

function displayLastRun(value: string | null | undefined) {
  return value ? new Date(value).toLocaleString() : 'Not yet run'
}

export function Watches() {
  const watches = useQuery({ queryKey: ['watches'], queryFn: api.watches })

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
            </tr>
          </thead>
          <tbody>
            {watches.data.map((watch) => (
              <tr key={watch.id} className="border-t" style={{ borderColor: 'var(--border)' }}>
                <td className="px-4 py-3 font-medium">
                  {watch.name}
                  {!watch.enabled && <span className="ml-2 text-xs" style={{ color: 'var(--text-muted)' }}>Paused</span>}
                </td>
                <td className="px-4 py-3 capitalize" style={{ color: 'var(--text-muted)' }}>{watch.kind.replace('_', ' ')}</td>
                <td className="px-4 py-3 text-right tabular-nums">{watch.wanted_count}</td>
                <td className="px-4 py-3" style={{ color: 'var(--text-muted)' }}>{displayLastRun(watch.last_run_at)}</td>
              </tr>
            ))}
          </tbody>
        </table>
        {watches.data.length === 0 && <p className="p-4" style={{ color: 'var(--text-muted)' }}>No watches yet.</p>}
      </div>
    </section>
  )
}

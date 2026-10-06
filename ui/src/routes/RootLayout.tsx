import { Link, Outlet } from '@tanstack/react-router'
import { useQuery } from '@tanstack/react-query'
import { api } from '../api'

/**
 * Polls GET /api/status and shows searches/hr and kill-switch state in the
 * nav bar. Returns null while loading or if the request fails (e.g. on the
 * login page where the endpoint returns 401).
 */
function StatusBar() {
  const { data } = useQuery({
    queryKey: ['status'],
    queryFn: api.status,
    refetchInterval: 30_000,
    retry: false,
  })

  if (!data) return null

  return (
    <div className="ml-auto flex items-center gap-4 text-xs" style={{ color: 'var(--text-muted)' }}>
      <span title="Search attempts in the last hour">
        {data.searches_last_hour}/hr
      </span>
      {data.kill_switch_active && (
        <span
          className="rounded px-2 py-0.5 font-medium"
          style={{ background: '#7f1d1d', color: '#fca5a5' }}
          title="Acquisition is paused — use POST /api/acquisition/pause to resume"
        >
          Kill switch on
        </span>
      )}
    </div>
  )
}

export function RootLayout() {
  return (
    <div className="min-h-screen flex flex-col">
      <nav
        className="border-b px-6 py-3 flex items-center gap-6 text-sm"
        style={{ borderColor: 'var(--border)', background: 'var(--bg-subtle)' }}
      >
        <span className="font-semibold" style={{ color: 'var(--accent)' }}>coda</span>
        <Link
          to="/watches"
          className="hover:underline"
          style={{ color: 'var(--text-muted)' }}
          activeProps={{ style: { color: 'var(--accent)' } }}
        >
          Watches
        </Link>
        <Link
          to="/wanted"
          className="hover:underline"
          style={{ color: 'var(--text-muted)' }}
          activeProps={{ style: { color: 'var(--accent)' } }}
        >
          Wanted
        </Link>
        <StatusBar />
      </nav>
      <main className="flex-1 p-6"><Outlet /></main>
    </div>
  )
}

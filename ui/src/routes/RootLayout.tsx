import { Link, Outlet } from '@tanstack/react-router'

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
      </nav>
      <main className="flex-1 p-6"><Outlet /></main>
    </div>
  )
}

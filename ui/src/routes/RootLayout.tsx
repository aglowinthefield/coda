import { Link, Outlet } from '@tanstack/react-router'
import { useEffect, useState } from 'react'
import { api, type ReplicaInfo } from '../api'

export function RootLayout() {
  const [replica, setReplica] = useState<ReplicaInfo | null>(null)
  const [replicaErr, setReplicaErr] = useState<string | null>(null)

  useEffect(() => {
    api.replica()
      .then(setReplica)
      .catch((e: Error) => setReplicaErr(e.message))
  }, [])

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
        <div className="ml-auto flex items-center gap-2">
          {replicaErr && (
            <span className="text-xs" style={{ color: 'var(--error)' }}>
              replica unreachable
            </span>
          )}
          {replica && (
            <span
              className="text-xs"
              style={{
                color: replica.stale ? 'var(--error)' : 'var(--text-muted)',
              }}
              title={`schema ${replica.schema_name}`}
            >
              MB {replica.snapshot_date} ({replica.age_days}d)
              {replica.stale && ' stale'}
            </span>
          )}
        </div>
      </nav>
      <main className="flex-1 p-6"><Outlet /></main>
    </div>
  )
}

import { useState } from 'react'
import { useNavigate } from '@tanstack/react-router'
import { api } from '../api'

export function Login() {
  const [password, setPassword] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  const navigate = useNavigate()

  async function handleSubmit(e: React.FormEvent) {
    e.preventDefault()
    setError(null)
    setLoading(true)
    try {
      await api.login(password)
      await navigate({ to: '/watches' })
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Login failed')
    } finally {
      setLoading(false)
    }
  }

  return (
    <div className="max-w-sm mx-auto mt-24">
      <h1
        className="text-2xl font-semibold mb-6 text-center"
        style={{ color: 'var(--text)' }}
      >
        coda
      </h1>
      <form
        onSubmit={handleSubmit}
        className="flex flex-col gap-4 rounded-lg border p-6"
        style={{ borderColor: 'var(--border)', background: 'var(--bg-subtle)' }}
      >
        <label className="flex flex-col gap-1 text-sm" style={{ color: 'var(--text-muted)' }}>
          Password
          <input
            type="password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            className="mt-1 rounded border px-3 py-2 text-sm outline-none focus:ring-2"
            style={{
              borderColor: 'var(--border)',
              background: 'var(--bg)',
              color: 'var(--text)',
            }}
            autoFocus
            required
          />
        </label>
        {error && (
          <p className="text-red-500 text-sm">{error}</p>
        )}
        <button
          type="submit"
          disabled={loading}
          className="rounded px-4 py-2 text-sm font-medium text-white disabled:opacity-50"
          style={{ background: 'var(--accent)' }}
        >
          {loading ? 'Signing in…' : 'Sign in'}
        </button>
      </form>
    </div>
  )
}

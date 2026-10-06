// Typed API helpers. All paths are relative so this works both via the
// dev-server proxy and when served directly from the Rust binary.

export interface Watch {
  id: number
  kind: string
  mbid: string
  name: string
  enabled: boolean
  filters: unknown
  last_run_at: string | null
  wanted_count: number
}

export interface WantedItem {
  id: number
  rg_mbid: string
  state: string
  source: string
  added_at: string
  artist: string | null
  title: string | null
  first_year: number | null
  primary_type: string | null
  owned: boolean
}

export type WantedState =
  | 'wanted'
  | 'searching'
  | 'candidates'
  | 'grabbing'
  | 'handed_off'
  | 'owned'
  | 'unavailable'
  | 'paused'

export type DepStatus = 'ok' | 'down' | 'not_configured'

export interface DepHealth {
  status: DepStatus
  latency_ms?: number
  error?: string
}

export interface HealthResponse {
  mb: DepHealth
  beets: DepHealth
  slskd: DepHealth
  betanin: DepHealth
}

// Throws on non-2xx with a readable message.
async function req<T>(
  path: string,
  opts?: RequestInit,
): Promise<T> {
  const res = await fetch(path, { credentials: 'include', ...opts })
  if (!res.ok) {
    let msg = res.statusText
    try {
      const body = await res.json() as { error?: string }
      if (body.error) msg = body.error
    } catch {
      // ignore
    }
    throw new Error(`${res.status}: ${msg}`)
  }
  return res.json() as Promise<T>
}

export const api = {
  health: () => req<HealthResponse>('/api/health'),

  login: (password: string) =>
    req<{ ok: boolean }>('/api/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ password }),
    }),

  watches: () => req<Watch[]>('/api/watches'),

  wanted: (state: WantedState = 'wanted', limit = 50) =>
    req<WantedItem[]>(`/api/wanted?state=${state}&limit=${limit}`),

  addWanted: (rg_mbid: string) =>
    req<{ added: boolean; reason: string; artist: string; title: string }>(
      '/api/wanted',
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ rg_mbid }),
      },
    ),
}

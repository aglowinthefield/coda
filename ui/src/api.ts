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

/** Payload of an SSE job state-change event from GET /api/events. */
export interface JobEvent {
  id: number
  job_kind: string
  attempt?: number
  error?: string
  is_terminal?: boolean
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

  /** Open an authenticated SSE stream of job state-change events. */
  events: () => new EventSource('/api/events', { withCredentials: true }),
}

// Typed API helpers. All paths are relative so this works both via the
// dev-server proxy and when served directly from the Rust binary.
//
// Types are sourced from api-schema.d.ts, which is generated from the server's
// OpenAPI spec. To regenerate after changing the Rust handlers:
//   1. cargo build -p coda-server
//   2. ./target/debug/coda-server --dump-openapi > ui/openapi.json
//   3. cd ui && npm run generate

import type { components } from './api-schema.d.ts'

export type Watch = components['schemas']['WatchOut']
export type WantedItem = components['schemas']['WantedOut']
export type AddWantedOut = components['schemas']['AddWantedOut']
export type AddWatchOut = components['schemas']['AddWatchOut']
export type LoginOk = components['schemas']['LoginOk']
export type DepHealth = components['schemas']['DepHealth']
export type HealthOut = components['schemas']['HealthOut']
export type ReplicaInfo = components['schemas']['ReplicaOut']
export type StatusMetrics = components['schemas']['StatusOut']

// The spec only says `string` for the state field; the valid values are
// defined by the domain model in docs/plan.md §Stage 2.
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
  if (res.status === 204) return undefined as unknown as T
  return res.json() as Promise<T>
}

export const api = {
  health: () => req<HealthOut>('/api/health'),

  login: (password: string) =>
    req<LoginOk>('/api/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ password }),
    }),

  watches: () => req<Watch[]>('/api/watches'),

  wanted: (state: WantedState = 'wanted', limit = 50) =>
    req<WantedItem[]>(`/api/wanted?state=${state}&limit=${limit}`),

  addWanted: (rg_mbid: string) =>
    req<AddWantedOut>(
      '/api/wanted',
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ rg_mbid }),
      },
    ),

  /** Open an authenticated SSE stream of job state-change events. */
  events: () => new EventSource('/api/events', { withCredentials: true }),
  addWatch: (kind: string, mbid: string) =>
    req<AddWatchOut>('/api/watches', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ kind, mbid }),
    }),

  deleteWatch: (id: number) =>
    req<void>(`/api/watches/${id}`, { method: 'DELETE' }),

  replica: () => req<ReplicaInfo>('/api/replica'),

  status: () => req<StatusMetrics>('/api/status'),
}

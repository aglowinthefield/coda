// Typed API helpers. All paths are relative so this works both via the
// dev-server proxy and when served directly from the Rust binary.
//
// Types are sourced from api-schema.d.ts, which is generated from the server's
// OpenAPI spec. To regenerate after changing the Rust handlers:
//   1. cargo build -p coda-server
//   2. ./target/debug/coda-server --dump-openapi > ui/openapi.json
//   3. cd ui && npm run generate

import type { components, operations } from './api-schema.d.ts'

export type Watch = components['schemas']['WatchOut']
export type WantedItem = components['schemas']['WantedOut']
export type AddWantedOut = components['schemas']['AddWantedOut']
export type AddWatchOut = components['schemas']['AddWatchOut']
export type LoginOk = components['schemas']['LoginOk']
export type DepHealth = components['schemas']['DepHealth']
export type HealthOut = components['schemas']['HealthOut']
export type ReplicaInfo = components['schemas']['ReplicaOut']
export type StatusMetrics = components['schemas']['StatusOut']
export type LibraryArtists = components['schemas']['LibraryArtistsOut']
export type LibraryArtist = components['schemas']['LibraryArtistOut']
type LibraryArtistsParams = NonNullable<operations['list_library_artists']['parameters']['query']>
export type LibrarySortKey = NonNullable<LibraryArtistsParams['sort']>
export type SortOrder = NonNullable<LibraryArtistsParams['order']>
export const LIBRARY_SORT_KEYS: readonly LibrarySortKey[] = [
  'name',
  'album_count',
  'latest_release',
  'mb_latest_release',
  'last_added',
]
type ArtistSearchOut = components['schemas']['ArtistSearchOut']
export type ArtistHit = components['schemas']['ArtistSearchHit']
export type ArtistPage = components['schemas']['ArtistPageOut']
export type ArtistReleaseGroup = components['schemas']['ArtistReleaseGroupOut']
export type WatchedLabels = components['schemas']['WatchedLabelsOut']
export type WatchedLabel = components['schemas']['WatchedLabelOut']
export type LabelHit = components['schemas']['LabelSearchHit']
export type LabelPage = components['schemas']['LabelPageOut']
export type LabelReleaseGroup = components['schemas']['LabelReleaseGroupOut']
export type Completeness = components['schemas']['Completeness']
export type Album = components['schemas']['AlbumOut']
export type AlbumRelease = components['schemas']['AlbumReleaseOut']
export type Track = components['schemas']['TrackOut']
export type LibraryCopy = components['schemas']['LibraryAlbumOut']
export type History = components['schemas']['HistoryOut']
export type Attempt = components['schemas']['AttemptOut']
export type Candidate = components['schemas']['CandidateOut']
export type WantedRow = components['schemas']['WantedRowOut']
export type MonitorState = components['schemas']['MonitorState']
export type SearchQueued = components['schemas']['SearchQueuedOut']
export type Grab = components['schemas']['GrabOut']
export type Handoff = components['schemas']['HandoffOut']
export type GrabResult = components['schemas']['GrabResultOut']
export type Activity = components['schemas']['ActivityOut']
export type ActivityItem = components['schemas']['ActivityItemOut']
export type ImporterSettings = components['schemas']['ImporterSettingsOut']
export type Imports = components['schemas']['ImportsOut']
export type ImportItem = components['schemas']['ImportOut']
export type ImportResult = components['schemas']['ImportResult']
export type ImportTab = 'all' | 'imported' | 'owned' | 'refused' | 'incomplete' | 'duplicate' | 'leftover'
export type DuplicateAction = components['schemas']['DuplicateAction']
/** The tabs whose folders can be deleted all at once. */
export type BulkTab = 'leftover' | 'incomplete'
export type DeletedFolders = components['schemas']['DeletedOut']
export type ImporterSettingsIn = components['schemas']['ImporterSettingsIn']
export type ImporterCheck = components['schemas']['ImporterCheckOut']
export type AcquisitionState = components['schemas']['AcquisitionOut']
export type AutoGrabFloor = components['schemas']['FloorBody']
export type AutoGrabLimits = components['schemas']['LimitsBody']
export type WatchFilters = NonNullable<components['schemas']['AddWatchBody']['filters']>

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
async function req<T>(path: string, opts?: RequestInit): Promise<T> {
  const res = await fetch(path, { credentials: 'include', ...opts })
  if (!res.ok) {
    let msg = res.statusText
    try {
      const body = (await res.json()) as { error?: string }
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

  importerSettings: () => req<ImporterSettings>('/api/settings/importer'),
  saveImporterSettings: (body: ImporterSettingsIn) =>
    req<ImporterSettings>('/api/settings/importer', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    }),
  testImporterSettings: (body: ImporterSettingsIn) =>
    req<ImporterCheck>('/api/settings/importer/test', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    }),
  acquisition: () => req<AcquisitionState>('/api/acquisition'),
  setAcquisitionPaused: (paused: boolean) =>
    req<AcquisitionState>('/api/acquisition/pause', { method: paused ? 'POST' : 'DELETE' }),
  autoGrabFloor: () => req<AutoGrabFloor>('/api/acquisition/auto-grab-floor'),
  autoGrabLimits: () => req<AutoGrabLimits>('/api/acquisition/auto-grab-limits'),
  setAutoGrabLimits: (limits: AutoGrabLimits) =>
    req<AutoGrabLimits>('/api/acquisition/auto-grab-limits', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(limits),
    }),
  setAutoGrabFloor: (auto_grab_floor: number) =>
    req<AutoGrabFloor>('/api/acquisition/auto-grab-floor', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ auto_grab_floor }),
    }),

  login: (password: string) =>
    req<LoginOk>('/api/login', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ password }),
    }),

  watches: () => req<Watch[]>('/api/watches'),

  /** Every row in the state; the Wanted page sorts and pages it locally. */
  wanted: (state: WantedState = 'wanted') => req<WantedItem[]>(`/api/wanted?state=${state}`),

  addWanted: (rg_mbid: string) =>
    req<AddWantedOut>('/api/wanted', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ rg_mbid }),
    }),

  /** Open an authenticated SSE stream of job state-change events. */
  events: () => new EventSource('/api/events', { withCredentials: true }),
  /** Posting again with new filters replaces the stored ones (same id). */
  addWatch: (kind: string, mbid: string, filters?: WatchFilters) =>
    req<AddWatchOut>('/api/watches', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ kind, mbid, filters }),
    }),

  deleteWatch: (id: number) => req<void>(`/api/watches/${id}`, { method: 'DELETE' }),

  libraryArtists: (q: string, sort: LibrarySortKey, order: SortOrder, limit: number, offset: number) =>
    req<LibraryArtists>(
      `/api/library/artists?${new URLSearchParams({ q, sort, order, limit: String(limit), offset: String(offset) })}`,
    ),

  // The server wraps the hits as { library_available, artists }; callers want the list.
  searchArtists: async (q: string, limit = 12) =>
    (await req<ArtistSearchOut>(`/api/artists/search?${new URLSearchParams({ q, limit: String(limit) })}`)).artists,

  artist: (mbid: string) => req<ArtistPage>(`/api/artists/${mbid}`),

  labels: () => req<WatchedLabels>('/api/labels'),
  activity: () => req<Activity>('/api/activity'),

  searchLabels: (q: string, limit = 12) =>
    req<LabelHit[]>(`/api/labels/search?${new URLSearchParams({ q, limit: String(limit) })}`),

  label: (mbid: string) => req<LabelPage>(`/api/labels/${mbid}`),

  album: (rgMbid: string, release?: string) =>
    req<Album>(`/api/albums/${rgMbid}${release ? `?${new URLSearchParams({ release })}` : ''}`),

  /** paused unmonitors, wanted monitors again; 409 carries the reason. */
  setMonitor: (id: number, state: MonitorState) =>
    req<WantedRow>(`/api/wanted/${id}`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ state }),
    }),

  /** Queues an interactive search; the result lands on the album's attempts. */
  searchNow: (id: number) => req<SearchQueued>(`/api/wanted/${id}/search`, { method: 'POST' }),

  /** Grab one candidate by hand; 409 carries why not (paused, busy, superseded). */
  grab: (candidateId: number) => req<GrabResult>(`/api/candidates/${candidateId}/grab`, { method: 'POST' }),

  /**
   * Send an answered hand-off through the importer again, optionally as
   * another release, and with what to do about a same-named library album.
   */
  retryHandoff: (id: number, releaseMbid?: string, duplicateAction?: DuplicateAction) =>
    req<void>(`/api/handoffs/${id}/retry`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ release_mbid: releaseMbid ?? null, duplicate_action: duplicateAction ?? null }),
    }),

  imports: (tab: ImportTab, page: number) =>
    req<Imports>(`/api/imports?${new URLSearchParams({ tab, page: String(page), per_page: '50' })}`),
  deleteImportFolder: (handoffId: number) =>
    req<DeletedFolders>(`/api/handoffs/${handoffId}/folder/delete`, { method: 'POST' }),
  deleteTabFolders: (tab: BulkTab) =>
    req<DeletedFolders>(`/api/imports/delete?${new URLSearchParams({ tab })}`, { method: 'POST' }),
  dismissGrab: (id: number) => req<void>(`/api/grabs/${id}/dismiss`, { method: 'POST' }),

  replica: () => req<ReplicaInfo>('/api/replica'),

  status: () => req<StatusMetrics>('/api/status'),
}

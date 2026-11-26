import { createRootRoute, createRoute, createRouter, redirect } from '@tanstack/react-router'
import { Album, type AlbumSearch } from './routes/Album'
import { Artist } from './routes/Artist'
import { Label } from './routes/Label'
import { Labels } from './routes/Labels'
import { Activity } from './routes/Activity'
import { Imports } from './routes/Imports'
import { LIBRARY_SORT_KEYS } from './api'
import { Library, type LibrarySearch } from './routes/Library'
import { Login } from './routes/Login'
import { RootLayout } from './routes/RootLayout'
import { Settings } from './routes/Settings'
import { Watches } from './routes/Watches'
import { Wanted } from './routes/Wanted'
import { api } from './api'

const rootRoute = createRootRoute({ component: RootLayout })

const loginRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/login',
  component: Login,
})

// Guard: redirect to /login when the API returns 401.
async function requireAuth() {
  try {
    await api.watches()
  } catch {
    throw redirect({ to: '/login' })
  }
}

const libraryRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/library',
  beforeLoad: requireAuth,
  validateSearch: (s: Record<string, unknown>): LibrarySearch => ({
    q: typeof s.q === 'string' && s.q ? s.q : undefined,
    page: Number(s.page) > 1 ? Math.floor(Number(s.page)) : undefined,
    sort: LIBRARY_SORT_KEYS.find((k) => k === s.sort),
    order: s.order === 'asc' || s.order === 'desc' ? s.order : undefined,
  }),
  component: Library,
})

const artistRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/artist/$mbid',
  beforeLoad: requireAuth,
  component: Artist,
})

const labelsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/labels',
  beforeLoad: requireAuth,
  component: Labels,
})

const activityRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/activity',
  beforeLoad: requireAuth,
  component: Activity,
})

const importsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/imports',
  beforeLoad: requireAuth,
  component: Imports,
})

const labelRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/label/$mbid',
  beforeLoad: requireAuth,
  component: Label,
})

const albumRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/album/$rgMbid',
  beforeLoad: requireAuth,
  validateSearch: (s: Record<string, unknown>): AlbumSearch => ({
    release: typeof s.release === 'string' && s.release ? s.release : undefined,
  }),
  component: Album,
})

const watchesRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/watches',
  beforeLoad: requireAuth,
  component: Watches,
})

const settingsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/settings',
  beforeLoad: requireAuth,
  component: Settings,
})

const wantedRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/wanted',
  beforeLoad: requireAuth,
  component: Wanted,
})

// Library is the landing page; it performs the authentication check.
const indexRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/',
  beforeLoad: () => {
    throw redirect({ to: '/library' })
  },
  component: () => null,
})

const routeTree = rootRoute.addChildren([
  indexRoute,
  loginRoute,
  libraryRoute,
  artistRoute,
  labelsRoute,
  activityRoute,
  importsRoute,
  labelRoute,
  albumRoute,
  watchesRoute,
  wantedRoute,
  settingsRoute,
])

export const router = createRouter({ routeTree })

// TypeScript module augmentation for TanStack Router
declare module '@tanstack/react-router' {
  interface Register {
    router: typeof router
  }
}

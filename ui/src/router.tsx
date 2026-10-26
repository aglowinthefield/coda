import {
  createRootRoute,
  createRoute,
  createRouter,
  redirect,
} from '@tanstack/react-router'
import { Library } from './routes/Library'
import { Login } from './routes/Login'
import { RootLayout } from './routes/RootLayout'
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
  component: Library,
})

const watchesRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/watches',
  beforeLoad: requireAuth,
  component: Watches,
})

const wantedRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/wanted',
  beforeLoad: requireAuth,
  component: Wanted,
})

// The watches route performs the authentication check.
const indexRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/',
  beforeLoad: () => { throw redirect({ to: '/watches' }) },
  component: () => null,
})

const routeTree = rootRoute.addChildren([
  indexRoute,
  loginRoute,
  libraryRoute,
  watchesRoute,
  wantedRoute,
])

export const router = createRouter({ routeTree })

// TypeScript module augmentation for TanStack Router
declare module '@tanstack/react-router' {
  interface Register {
    router: typeof router
  }
}

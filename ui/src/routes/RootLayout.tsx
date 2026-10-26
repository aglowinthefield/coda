import { Outlet, useRouterState } from '@tanstack/react-router'
import { useQuery } from '@tanstack/react-query'
import { TriangleAlertIcon } from 'lucide-react'
import { api, type DepHealth } from '@/api'
import { AppSidebar } from '@/components/app-sidebar'
import { SearchPalette } from '@/components/search-palette'
import { ThemeToggle } from '@/components/theme-toggle'
import { Badge } from '@/components/ui/badge'
import { Separator } from '@/components/ui/separator'
import { SidebarInset, SidebarProvider, SidebarTrigger } from '@/components/ui/sidebar'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { cn } from '@/lib/utils'

const DEP_LABELS: Record<string, string> = {
  mb: 'MusicBrainz replica',
  beets: 'beets library',
  slskd: 'slskd',
  betanin: 'betanin',
}

/** MusicBrainz snapshot date and age from GET /api/replica. */
function ReplicaInfo() {
  const replica = useQuery({
    queryKey: ['replica'],
    queryFn: api.replica,
    retry: false,
    staleTime: Infinity,
  })

  if (replica.isError) {
    return <span className="text-xs text-destructive">Replica unreachable</span>
  }
  if (!replica.data) return null
  const r = replica.data
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span className={cn('text-xs', r.stale ? 'text-destructive' : 'text-muted-foreground')}>
          MB {r.snapshot_date} ({r.age_days}d){r.stale && ' stale'}
        </span>
      </TooltipTrigger>
      <TooltipContent>Schema {r.schema_name}</TooltipContent>
    </Tooltip>
  )
}

/**
 * Polls GET /api/status and shows searches/hr and kill-switch state.
 * Renders nothing while loading or if the request fails.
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
    <div className="flex items-center gap-3 text-xs text-muted-foreground">
      <Tooltip>
        <TooltipTrigger asChild>
          <span>{data.searches_last_hour}/hr</span>
        </TooltipTrigger>
        <TooltipContent>Search attempts in the last hour</TooltipContent>
      </Tooltip>
      {data.kill_switch_active && (
        <Tooltip>
          <TooltipTrigger asChild>
            <Badge variant="destructive">Kill switch on</Badge>
          </TooltipTrigger>
          <TooltipContent>Acquisition is paused. Use DELETE /api/acquisition/pause to resume.</TooltipContent>
        </Tooltip>
      )}
    </div>
  )
}

function DependencyBanner() {
  const health = useQuery({
    queryKey: ['health'],
    queryFn: api.health,
    refetchInterval: 30_000,
    // The banner is informational: a health-check failure must not crash
    // the page or surface as an unhandled error boundary.
    throwOnError: false,
  })

  const depsDown: string[] = health.data
    ? (Object.entries(health.data) as [string, DepHealth][])
        .filter(([, d]) => d.status === 'down')
        .map(([name]) => DEP_LABELS[name] ?? name)
    : []

  if (depsDown.length === 0) return null
  return (
    <div
      role="alert"
      className="flex items-center gap-2 border-b border-destructive/30 bg-destructive/10 px-6 py-2 text-sm text-destructive"
    >
      <TriangleAlertIcon className="size-4 shrink-0" />
      {depsDown.join(', ')} unavailable. Jobs are paused until the connection is restored.
    </div>
  )
}

export function RootLayout() {
  const pathname = useRouterState({ select: (s) => s.location.pathname })

  // The login page stands alone; the shell's queries would only 401 there.
  if (pathname === '/login') return <Outlet />

  return (
    <SidebarProvider>
      <AppSidebar />
      <SidebarInset>
        <header className="sticky top-0 z-10 flex h-14 shrink-0 items-center gap-3 border-b bg-background/85 px-4 backdrop-blur">
          <SidebarTrigger className="-ml-1" />
          <Separator orientation="vertical" className="h-4! self-center!" />
          <SearchPalette />
          <div className="ml-auto flex items-center gap-4">
            <ReplicaInfo />
            <StatusBar />
            <ThemeToggle />
          </div>
        </header>
        <DependencyBanner />
        <div className="flex-1 px-6 py-8 lg:px-10">
          <Outlet />
        </div>
      </SidebarInset>
    </SidebarProvider>
  )
}

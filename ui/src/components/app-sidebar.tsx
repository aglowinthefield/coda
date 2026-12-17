import { Link, useRouterState } from '@tanstack/react-router'
import { useQuery } from '@tanstack/react-query'
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarGroupContent,
  SidebarGroupLabel,
  SidebarHeader,
  SidebarMenu,
  SidebarMenuBadge,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarRail,
} from '@/components/ui/sidebar'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { CodaMark } from '@/components/coda-mark'
import { api, type DepHealth, type HealthOut } from '@/api'
import { NAV } from '@/lib/nav'
import { useActivity } from '@/hooks/use-activity'
import { useImports } from '@/hooks/use-imports'
import { cn } from '@/lib/utils'

const DEP_LABELS: Record<keyof HealthOut, string> = {
  mb: 'MusicBrainz replica',
  beets: 'beets library',
  slskd: 'slskd',
  importer: 'importer',
}

function depSummary(d: DepHealth): string {
  if (d.status === 'ok') return d.latency_ms != null ? `ok, ${d.latency_ms} ms` : 'ok'
  if (d.status === 'not_configured') return 'not configured'
  return d.error ? `down: ${d.error}` : 'down'
}

/** One line per dependency from GET /api/health (shared query with RootLayout). */
function DependencyList() {
  const health = useQuery({
    queryKey: ['health'],
    queryFn: api.health,
    refetchInterval: 30_000,
    throwOnError: false,
  })
  if (!health.data) return null
  const entries = Object.entries(health.data) as [keyof HealthOut, DepHealth][]
  return (
    <ul className="flex flex-col gap-1 px-2 text-xs text-sidebar-foreground/70 group-data-[collapsible=icon]:hidden">
      {entries.map(([name, dep]) => (
        <li key={name}>
          <Tooltip>
            <TooltipTrigger asChild>
              <span className="flex items-center gap-2">
                <span
                  aria-hidden="true"
                  className={cn(
                    'size-1.5 rounded-full',
                    dep.status === 'ok' && 'bg-state-owned',
                    dep.status === 'down' && 'bg-destructive',
                    dep.status === 'not_configured' && 'border border-sidebar-foreground/40',
                  )}
                />
                {DEP_LABELS[name] ?? name}
                <span className="sr-only">: {depSummary(dep)}</span>
              </span>
            </TooltipTrigger>
            <TooltipContent side="right">{depSummary(dep)}</TooltipContent>
          </Tooltip>
        </li>
      ))}
    </ul>
  )
}

/** Downloads in motion plus those waiting on you, for the Activity entry. */
function useActivityCount() {
  const activity = useActivity()
  const d = activity.data
  return d ? d.downloading.length + d.attention.length : 0
}

/**
 * Hand-offs waiting on you (refused, incomplete or duplicate), for the
 * Imports entry.
 * Reads the Imports page's default tab, so that page and the sidebar share
 * one cached request.
 */
function useWaitingCount() {
  const counts = useImports('refused', 1).data?.counts
  return counts ? counts.refused + counts.incomplete + counts.duplicate : 0
}

export function AppSidebar() {
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  const counts: Partial<Record<string, number>> = {
    '/activity': useActivityCount(),
    '/imports': useWaitingCount(),
  }
  return (
    <Sidebar collapsible="icon">
      <SidebarHeader>
        <SidebarMenu>
          <SidebarMenuItem>
            <SidebarMenuButton size="lg" asChild tooltip="coda">
              <Link to="/library">
                <span className="flex aspect-square size-8 items-center justify-center rounded-md bg-sidebar-primary text-sidebar-primary-foreground">
                  <CodaMark className="size-5" />
                </span>
                <span className="font-heading text-xl font-semibold tracking-tight">coda</span>
              </Link>
            </SidebarMenuButton>
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarHeader>
      <SidebarContent>
        <SidebarGroup>
          <SidebarGroupContent>
            <SidebarMenu>
              {NAV.map((item) => (
                <SidebarMenuItem key={item.to}>
                  <SidebarMenuButton
                    asChild
                    tooltip={item.label}
                    isActive={pathname === item.to || pathname.startsWith(`${item.to}/`)}
                  >
                    <Link to={item.to}>
                      <item.icon />
                      <span>{item.label}</span>
                    </Link>
                  </SidebarMenuButton>
                  {(counts[item.to] ?? 0) > 0 && <SidebarMenuBadge>{counts[item.to]}</SidebarMenuBadge>}
                </SidebarMenuItem>
              ))}
            </SidebarMenu>
          </SidebarGroupContent>
        </SidebarGroup>
      </SidebarContent>
      <SidebarFooter>
        <SidebarGroup className="p-0">
          <SidebarGroupLabel>Services</SidebarGroupLabel>
          <DependencyList />
        </SidebarGroup>
      </SidebarFooter>
      <SidebarRail />
    </Sidebar>
  )
}

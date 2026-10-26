import { Switch } from '@/components/ui/switch'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { useAlbumMonitor } from '@/hooks/use-monitor'

/**
 * Lidarr-style per-album monitor switch. On means coda searches for it; off
 * (paused) keeps the history but stops searches and discovery re-adding it.
 */
export function AlbumMonitorToggle({
  rgMbid,
  title,
  owned,
  wanted,
  size = 'sm',
}: {
  rgMbid: string
  title: string
  owned: boolean
  wanted?: { id: number; state: string } | null
  size?: 'sm' | 'default'
}) {
  const monitor = useAlbumMonitor()
  const monitored = wanted != null && wanted.state !== 'paused' && wanted.state !== 'owned'
  // Owned and not tracked: nothing to monitor, and a dead switch on every
  // owned row is noise. A wanted row that beets now owns still shows, so it
  // can be paused.
  if (owned && !monitored) return null
  const label = monitored
      ? 'Monitored: coda searches for it. Switch off to pause.'
      : 'Not monitored. Switch on to want it.'

  return (
    <Tooltip>
      <TooltipTrigger asChild>
        {/* The span keeps the tooltip working while the switch is disabled. */}
        <span className="inline-flex">
          <Switch
            size={size}
            checked={monitored}
            disabled={monitor.isPending}
            aria-label={`Monitor ${title}`}
            onCheckedChange={(on) => monitor.mutate({ rgMbid, title, wantedId: wanted?.id, monitor: on })}
          />
        </span>
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  )
}

import { useState } from 'react'
import { EyeIcon, EyeOffIcon, Loader2Icon } from 'lucide-react'
import type { ArtistPage } from '@/api'
import { Button } from '@/components/ui/button'
import { Checkbox } from '@/components/ui/checkbox'
import { Label } from '@/components/ui/label'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { PRIMARY_TYPES } from '@/components/artist/groups'
import { useWatchMonitor } from '@/hooks/use-monitor'

/** What the toggle needs from an artist or label page. */
export interface MonitorWatchProps {
  kind: 'artist' | 'label'
  mbid: string
  name: string
  watch?: { id: number; enabled: boolean; discovering: boolean } | null
  filter: ArtistPage['filter']
}

/**
 * Monitor toggle for an artist or label watch. Opening it shows which
 * primary types discovery will queue; the defaults come from the page's
 * effective filter, so an unwatched page starts at discovery's own default.
 */
export function MonitorWatch({ kind, mbid, name, watch, filter }: MonitorWatchProps) {
  const [open, setOpen] = useState(false)
  const [types, setTypes] = useState<string[]>(filter.primary)
  const monitor = useWatchMonitor()

  const toggle = (t: string, on: boolean) =>
    setTypes((cur) => (on ? PRIMARY_TYPES.filter((p) => p === t || cur.includes(p)) : cur.filter((p) => p !== t)))

  const save = () =>
    monitor.mutate(
      {
        kind,
        mbid,
        name,
        watchId: watch?.id,
        // Carry the rest of the filter over; see WatchMonitorInput.filters.
        filters: { ...filter, primary: types },
      },
      { onSuccess: () => setOpen(false) },
    )

  const unchanged = watch != null && types.join() === filter.primary.join()

  return (
    <Popover
      open={open}
      onOpenChange={(o) => {
        setOpen(o)
        if (o) setTypes(filter.primary)
      }}
    >
      <PopoverTrigger asChild>
        {watch ? (
          <Button variant="outline" className="border-primary/40 text-primary hover:text-primary">
            {watch.discovering ? <Loader2Icon className="animate-spin" /> : <EyeIcon />}
            {watch.discovering ? 'Finding albums…' : watch.enabled ? 'Monitored' : 'Monitored, paused'}
          </Button>
        ) : (
          <Button>
            <EyeIcon />
            {kind === 'artist' ? 'Monitor artist' : 'Monitor label'}
          </Button>
        )}
      </PopoverTrigger>
      <PopoverContent align="end" className="w-72">
        <p className="font-medium">{watch ? 'Monitored types' : `Monitor ${name}`}</p>
        <p className="mt-1 text-sm text-muted-foreground">
          coda queues missing release groups of these types, now and as new ones appear.
        </p>
        <fieldset className="mt-3 grid grid-cols-2 gap-2">
          <legend className="sr-only">Primary types</legend>
          {PRIMARY_TYPES.map((t) => (
            <Label key={t} className="font-normal">
              <Checkbox checked={types.includes(t)} onCheckedChange={(c) => toggle(t, c === true)} />
              {t}
            </Label>
          ))}
        </fieldset>
        {filter.excluded_secondary.length > 0 && (
          <p className="mt-3 text-xs text-muted-foreground">
            Skips {filter.excluded_secondary.join(', ')} releases
            {filter.official_only && ' and unofficial ones'}
            {kind === 'label' && filter.exclude_various_artists && ', and Various Artists compilations'}.
          </p>
        )}
        <div className="mt-4 flex items-center justify-between gap-2">
          {watch ? (
            <Button
              variant="ghost"
              size="sm"
              className="text-muted-foreground hover:text-destructive"
              disabled={monitor.isPending}
              onClick={() =>
                monitor.mutate({ kind, mbid, name, watchId: watch.id }, { onSuccess: () => setOpen(false) })
              }
            >
              <EyeOffIcon />
              Stop monitoring
            </Button>
          ) : (
            <span />
          )}
          <Button size="sm" disabled={monitor.isPending || types.length === 0 || unchanged} onClick={save}>
            {monitor.isPending ? 'Saving…' : watch ? 'Save types' : 'Start monitoring'}
          </Button>
        </div>
      </PopoverContent>
    </Popover>
  )
}

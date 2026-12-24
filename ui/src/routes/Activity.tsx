import { Link } from '@tanstack/react-router'
import type { ReactNode } from 'react'
import type { ActivityItem } from '@/api'
import { GrabDetail } from '@/components/album/grabs'
import { PageHeader } from '@/components/page-header'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { useActivity, useDismissGrab } from '@/hooks/use-activity'

/** The last segment of a Soulseek path, which is the folder the peer named. */
function folderName(remote: string) {
  const parts = remote.split('\\').filter(Boolean)
  return parts[parts.length - 1] ?? remote
}

function ActivityRow({ item }: { item: ActivityItem }) {
  const dismiss = useDismissGrab()
  // A stall or failure sits in Recent; dismissing hides it from the list.
  const dismissable = ['stalled', 'failed'].includes(item.grab.state)
  return (
    <li className="flex flex-col gap-2 rounded-lg border bg-card px-4 py-3">
      <div className="flex flex-wrap items-baseline justify-between gap-x-4 gap-y-1">
        <div className="min-w-0">
          <Link
            to="/album/$rgMbid"
            params={{ rgMbid: item.rg_mbid }}
            className="font-medium hover:text-primary hover:underline underline-offset-4"
          >
            {item.title ?? item.rg_mbid}
          </Link>
          {item.artist && <span className="text-muted-foreground"> by {item.artist}</span>}
        </div>
        <p className="truncate text-xs text-muted-foreground" title={item.remote_folder}>
          from <span className="text-foreground">{item.peer}</span>, {folderName(item.remote_folder)}, {item.file_count}{' '}
          {item.file_count === 1 ? 'file' : 'files'}
        </p>
      </div>
      <GrabDetail grab={item.grab} />
      {item.superseded && <p className="text-xs text-muted-foreground">Replaced by a newer download of this album.</p>}
      {dismissable && (
        <div>
          <Button variant="outline" size="sm" disabled={dismiss.isPending} onClick={() => dismiss.mutate(item.grab.id)}>
            Dismiss
          </Button>
        </div>
      )}
    </li>
  )
}

function Section({
  title,
  empty,
  items,
  children,
}: {
  title: string
  empty: string
  items: ActivityItem[] | undefined
  children?: ReactNode
}) {
  return (
    <section className="mb-8" aria-labelledby={`activity-${title}`}>
      <h2 id={`activity-${title}`} className="mb-1 font-heading text-lg font-semibold">
        {title}
        {items && items.length > 0 && (
          <span className="ml-2 text-sm font-normal text-muted-foreground">{items.length}</span>
        )}
      </h2>
      {children}
      {items === undefined ? (
        <Skeleton className="mt-2 h-20 w-full" />
      ) : items.length === 0 ? (
        <p className="mt-2 text-sm text-muted-foreground">{empty}</p>
      ) : (
        <ol className="mt-2 flex flex-col gap-2">
          {items.map((i) => (
            <ActivityRow key={i.grab.id} item={i} />
          ))}
        </ol>
      )}
    </section>
  )
}

export function Activity() {
  const activity = useActivity()
  const data = activity.data
  return (
    <section className="mx-auto max-w-5xl">
      <PageHeader title="Activity" description="Downloads coda has sent to slskd, from queued to handed off." />
      {activity.isError && (
        <p role="alert" className="mb-4 text-sm text-destructive">
          {activity.error.message}
        </p>
      )}
      {data?.paused && (
        <p className="mb-4 rounded-lg border border-state-unavailable/30 bg-state-unavailable/10 px-4 py-2 text-sm">
          Acquisition is paused: nothing new is sent to slskd or handed to the importer.
        </p>
      )}
      {data?.waiting_for_space && (
        <p className="mb-4 rounded-lg border border-state-unavailable/30 bg-state-unavailable/10 px-4 py-2 text-sm">
          Some automatic downloads are waiting: {data.waiting_for_space}
        </p>
      )}
      <Section title="Downloading" empty="Nothing is downloading." items={data?.downloading} />
      <Section title="Needs attention" empty="Nothing is waiting on you." items={data?.attention}>
        <p className="text-sm text-muted-foreground">Downloaded but not yet taken by the importer.</p>
      </Section>
      <Section title="Recent" empty="No finished downloads yet." items={data?.recent} />
    </section>
  )
}

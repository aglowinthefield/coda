import { useEffect, useState } from 'react'
import { LoaderCircleIcon, SearchIcon } from 'lucide-react'
import { toast } from 'sonner'
import type { Album } from '@/api'
import { Button } from '@/components/ui/button'
import { useSearchNow } from '@/hooks/use-monitor'
import { GIVE_UP_MS, searchFinished, type PendingSearch } from './pending-search'

export function SearchNowButton({
  album,
  pending,
  onPending,
}: {
  album: Album
  pending: PendingSearch | null
  onPending: (p: PendingSearch | null) => void
}) {
  const search = useSearchNow()
  const [, tick] = useState(0)

  useEffect(() => {
    if (!pending) return
    if (searchFinished(album, pending)) {
      const outcome = album.attempts[0].outcome
      toast.success(`Search finished: ${outcome?.replace(/_/g, ' ')}`)
      onPending(null)
    } else if (Date.now() - pending.since > GIVE_UP_MS) {
      toast.warning('Search still running; reload later for the result')
      onPending(null)
    }
  }, [album, pending, onPending])

  // Re-render each 5 s so the give-up check runs even without new data.
  useEffect(() => {
    if (!pending) return
    const t = setInterval(() => tick((n) => n + 1), 5000)
    return () => clearInterval(t)
  }, [pending])

  const wanted = album.wanted
  if (!wanted || album.owned || wanted.state === 'paused') return null
  const busy = search.isPending || pending != null || wanted.state === 'searching'

  return (
    <Button
      variant="outline"
      disabled={busy}
      onClick={() =>
        search.mutate(wanted.id, {
          onSuccess: () => {
            toast.info(`Searching Soulseek for ${album.title}`)
            onPending({ baseline: album.attempts[0]?.id ?? 0, since: Date.now() })
          },
        })
      }
    >
      {busy ? <LoaderCircleIcon className="animate-spin" /> : <SearchIcon />}
      {busy ? 'Searching…' : 'Search now'}
    </Button>
  )
}

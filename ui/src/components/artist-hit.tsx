import { EyeIcon } from 'lucide-react'
import type { ArtistHit } from '@/api'
import { artistFacts, plural } from '@/lib/format'

/** One MusicBrainz artist search result; shared by the palette and Add artist. */
export function ArtistHitSummary({ hit }: { hit: ArtistHit }) {
  const facts = artistFacts(hit)
  return (
    <div className="flex min-w-0 flex-1 items-center gap-3">
      <div className="min-w-0 flex-1">
        <div className="truncate font-medium">
          {hit.name}
          {hit.disambiguation && (
            <span className="ml-1.5 font-normal text-muted-foreground">({hit.disambiguation})</span>
          )}
        </div>
        {(facts.length > 0 || hit.sort_name !== hit.name) && (
          <div className="truncate text-xs text-muted-foreground">
            {[hit.sort_name !== hit.name ? hit.sort_name : null, ...facts].filter(Boolean).join(', ')}
          </div>
        )}
      </div>
      <div className="flex shrink-0 items-center gap-3 text-xs">
        {hit.in_library > 0 && <span className="text-state-owned">{plural(hit.in_library, 'album')} owned</span>}
        {hit.watch_id != null && (
          <span className="flex items-center gap-1 text-primary">
            <EyeIcon className="size-3.5" />
            Monitored
          </span>
        )}
      </div>
    </div>
  )
}

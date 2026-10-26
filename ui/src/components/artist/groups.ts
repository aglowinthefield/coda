import type { ArtistReleaseGroup } from '@/api'

/** The buckets the artist page groups by; MB's Broadcast and Other share one. */
export const TYPE_BUCKETS = ['Album', 'EP', 'Single', 'Other'] as const
export type TypeBucket = (typeof TYPE_BUCKETS)[number]

export const BUCKET_TITLE: Record<TypeBucket, string> = {
  Album: 'Albums',
  EP: 'EPs',
  Single: 'Singles',
  Other: 'Other releases',
}

/** MusicBrainz primary types a watch can monitor, in MB's own order. */
export const PRIMARY_TYPES = ['Album', 'EP', 'Single', 'Broadcast', 'Other'] as const

export function bucketOf(g: ArtistReleaseGroup): TypeBucket {
  const t = g.primary_type
  return t === 'Album' || t === 'EP' || t === 'Single' ? t : 'Other'
}

/** Oldest first; undated last, as an unknown year is usually an obscure later item. */
export function byYear(a: ArtistReleaseGroup, b: ArtistReleaseGroup) {
  return (a.first_year ?? 9999) - (b.first_year ?? 9999) || a.title.localeCompare(b.title)
}

export type GroupStatus = 'owned' | 'wanted' | 'missing'

export function statusOf(g: ArtistReleaseGroup): GroupStatus {
  if (g.owned) return 'owned'
  return g.wanted ? 'wanted' : 'missing'
}

import type { LabelReleaseGroup } from '@/api'
import type { SortAccessors } from '@/lib/use-sort'

export type LabelSortKey = 'year' | 'title' | 'artist' | 'type' | 'status'
export const LABEL_SORT: SortAccessors<LabelReleaseGroup, LabelSortKey> = {
  year: (g) => g.first_year,
  title: (g) => g.title,
  artist: (g) => g.artist,
  type: (g) => g.primary_type,
  status: (g) => (g.owned ? 0 : g.wanted ? 1 : 2),
}

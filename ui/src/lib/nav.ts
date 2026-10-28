import { ArrowDownToLineIcon, DiscIcon, EyeIcon, ListMusicIcon, TagIcon, type LucideIcon } from 'lucide-react'

export interface NavEntry {
  to: '/library' | '/labels' | '/wanted' | '/activity' | '/watches'
  label: string
  icon: LucideIcon
}

// The sidebar and the search palette both read this list.
export const NAV: NavEntry[] = [
  { to: '/library', label: 'Library', icon: DiscIcon },
  { to: '/labels', label: 'Labels', icon: TagIcon },
  { to: '/wanted', label: 'Wanted', icon: ListMusicIcon },
  { to: '/activity', label: 'Activity', icon: ArrowDownToLineIcon },
  { to: '/watches', label: 'Watches', icon: EyeIcon },
]

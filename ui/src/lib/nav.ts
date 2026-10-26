import { DiscIcon, EyeIcon, ListMusicIcon, type LucideIcon } from 'lucide-react'

export interface NavEntry {
  to: '/library' | '/wanted' | '/watches'
  label: string
  icon: LucideIcon
}

// The sidebar and the search palette both read this list.
export const NAV: NavEntry[] = [
  { to: '/library', label: 'Library', icon: DiscIcon },
  { to: '/wanted', label: 'Wanted', icon: ListMusicIcon },
  { to: '/watches', label: 'Watches', icon: EyeIcon },
]

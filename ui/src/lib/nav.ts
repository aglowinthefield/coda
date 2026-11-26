import {
  ArrowDownToLineIcon,
  DiscIcon,
  EyeIcon,
  FolderInputIcon,
  ListMusicIcon,
  SettingsIcon,
  TagIcon,
  type LucideIcon,
} from 'lucide-react'

export interface NavEntry {
  to: '/library' | '/labels' | '/wanted' | '/activity' | '/imports' | '/watches' | '/settings'
  label: string
  icon: LucideIcon
}

// The sidebar and the search palette both read this list.
export const NAV: NavEntry[] = [
  { to: '/library', label: 'Library', icon: DiscIcon },
  { to: '/labels', label: 'Labels', icon: TagIcon },
  { to: '/wanted', label: 'Wanted', icon: ListMusicIcon },
  { to: '/activity', label: 'Activity', icon: ArrowDownToLineIcon },
  { to: '/imports', label: 'Imports', icon: FolderInputIcon },
  { to: '/watches', label: 'Watches', icon: EyeIcon },
  { to: '/settings', label: 'Settings', icon: SettingsIcon },
]

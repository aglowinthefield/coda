import Anser from 'anser'
import { cn } from '@/lib/utils'

/** The basic colours only: beets uses no others, and the rest render as plain text. */
const COLOR: Record<string, string> = {
  'ansi-red': 'text-red-700 dark:text-red-400',
  'ansi-green': 'text-green-700 dark:text-green-400',
  'ansi-yellow': 'text-yellow-700 dark:text-yellow-400',
  'ansi-blue': 'text-blue-700 dark:text-blue-400',
  'ansi-magenta': 'text-purple-700 dark:text-purple-400',
  'ansi-cyan': 'text-cyan-700 dark:text-cyan-400',
  // White is a terminal's default text; beets uses it for asides like track lengths.
  'ansi-white': 'text-muted-foreground',
}

/** A command's output with its terminal colour codes shown as colours. */
export function AnsiText({ children }: { children: string }) {
  return Anser.ansiToJson(children, { json: true, remove_empty: true, use_classes: true }).map((part, i) => (
    <span
      key={i}
      className={cn(
        COLOR[part.fg],
        part.decorations.includes('bold') && 'font-semibold',
        part.decorations.includes('dim') && 'opacity-70',
      )}
    >
      {part.content}
    </span>
  ))
}

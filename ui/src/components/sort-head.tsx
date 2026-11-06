import { ArrowDownIcon, ArrowUpIcon } from 'lucide-react'
import { TableHead } from '@/components/ui/table'
import type { SortState } from '@/lib/use-sort'
import { cn } from '@/lib/utils'

/** A column header that sorts its table when clicked. */
export function SortHead<K extends string>({
  label,
  sortKey,
  sort,
  className,
}: {
  label: string
  sortKey: K
  sort: Pick<SortState<K>, 'key' | 'dir' | 'toggle'>
  /** Width and alignment; `text-right` also right-aligns the button. */
  className?: string
}) {
  const active = sort.key === sortKey
  const Arrow = sort.dir === 'asc' ? ArrowUpIcon : ArrowDownIcon
  return (
    <TableHead className={className} aria-sort={active ? (sort.dir === 'asc' ? 'ascending' : 'descending') : 'none'}>
      <button
        type="button"
        onClick={() => sort.toggle(sortKey)}
        className={cn(
          'inline-flex items-center gap-1 hover:text-foreground',
          className?.includes('text-right') && 'w-full justify-end',
          active && 'text-foreground',
        )}
      >
        {label}
        {active && <Arrow className="size-3.5" />}
      </button>
    </TableHead>
  )
}

import type { ReactNode } from 'react'
import { Skeleton } from '@/components/ui/skeleton'
import { TableCell, TableRow } from '@/components/ui/table'

/**
 * Bordered surface for list pages. The table header gets a muted band so
 * dense rows stay readable without zebra striping.
 */
export function TableFrame({ children }: { children: ReactNode }) {
  return (
    <div className="overflow-hidden rounded-lg border bg-card [&_thead]:bg-muted/50 [&_th]:h-9 [&_th]:px-4 [&_th]:text-xs [&_th]:font-medium [&_th]:text-muted-foreground [&_td]:px-4 [&_td]:py-2">
      {children}
    </div>
  )
}

/** Placeholder rows while a query is pending. */
export function SkeletonRows({ columns, rows = 6 }: { columns: number; rows?: number }) {
  return Array.from({ length: rows }, (_, r) => (
    <TableRow key={r}>
      {Array.from({ length: columns }, (_, c) => (
        <TableCell key={c}>
          <Skeleton className={c === 0 ? 'h-4 w-48' : 'h-4 w-16'} />
        </TableCell>
      ))}
    </TableRow>
  ))
}

/** Full-width row for empty and error states. */
export function MessageRow({ columns, children }: { columns: number; children: ReactNode }) {
  return (
    <TableRow className="hover:bg-transparent">
      <TableCell colSpan={columns} className="py-10! text-center text-muted-foreground">
        {children}
      </TableCell>
    </TableRow>
  )
}

import { ChevronLeftIcon, ChevronRightIcon } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { cn } from '@/lib/utils'

/** Previous / next under a table. Renders nothing for a single page. */
export function Pager({
  page,
  pages,
  onPage,
  className = 'mt-4',
}: {
  page: number
  pages: number
  onPage: (page: number) => void
  className?: string
}) {
  if (pages <= 1) return null
  return (
    <nav aria-label="Pages" className={cn('flex items-center justify-end gap-2 text-sm', className)}>
      <Button variant="outline" size="sm" disabled={page <= 1} onClick={() => onPage(page - 1)}>
        <ChevronLeftIcon />
        Previous
      </Button>
      <span className="px-2 text-muted-foreground tabular-nums">
        Page {page} of {pages}
      </span>
      <Button variant="outline" size="sm" disabled={page >= pages} onClick={() => onPage(page + 1)}>
        Next
        <ChevronRightIcon />
      </Button>
    </nav>
  )
}

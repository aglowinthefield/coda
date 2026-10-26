import { Badge } from '@/components/ui/badge'
import { StatusBadge } from '@/components/status-badge'
import { cn } from '@/lib/utils'

/**
 * Owned wins over any wanted state: beets is the authority, and a wanted row
 * can lag an import by one sweep. Neither owned nor tracked reads "Missing".
 */
export function AlbumStatus({
  owned,
  wanted,
  className,
}: {
  owned: boolean
  wanted?: { state: string } | null
  className?: string
}) {
  if (owned) return <StatusBadge state="owned" className={className} />
  if (wanted) return <StatusBadge state={wanted.state} className={className} />
  return (
    <Badge variant="outline" className={cn('border-dashed text-muted-foreground', className)}>
      Missing
    </Badge>
  )
}

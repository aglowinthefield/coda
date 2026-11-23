import { TriangleAlertIcon } from 'lucide-react'

/**
 * Shown when beets' library.db couldn't be read for this page. Without it every
 * album looks unowned, and monitoring from that view is how duplicates happen;
 * the server also refuses to add wanted items while it can't check ownership.
 */
export function LibraryUnavailable({ available }: { available: boolean }) {
  if (available) return null
  return (
    <div
      role="alert"
      className="mb-6 flex items-start gap-3 rounded-lg border border-destructive/40 bg-destructive/10 px-4 py-3 text-sm"
    >
      <TriangleAlertIcon className="mt-0.5 size-4 shrink-0 text-destructive" />
      <p>
        <span className="font-medium">The beets library can't be read right now.</span> Ownership below is unknown, not
        "missing", and monitoring is refused until beets is back.
      </p>
    </div>
  )
}

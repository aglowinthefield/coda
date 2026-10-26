import { DiscIcon } from 'lucide-react'
import { PageHeader } from '@/components/page-header'

/** Placeholder until the Library endpoints land; the route already exists. */
export function Library() {
  return (
    <section className="mx-auto max-w-6xl">
      <PageHeader title="Library" description="Artists and albums in your beets library, with what coda still wants." />
      <div className="flex flex-col items-center justify-center gap-3 rounded-xl border border-dashed px-6 py-20 text-center">
        <DiscIcon className="size-8 text-primary" />
        <p className="font-heading text-lg font-medium">Coming soon</p>
        <p className="max-w-sm text-sm text-muted-foreground">
          Browse by artist and album here. Until then, Wanted lists what coda is looking for.
        </p>
      </div>
    </section>
  )
}

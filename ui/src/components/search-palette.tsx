import { useEffect, useState } from 'react'
import { useNavigate } from '@tanstack/react-router'
import { SearchIcon } from 'lucide-react'
import {
  Command,
  CommandDialog,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
} from '@/components/ui/command'
import { NAV } from '@/lib/nav'

/**
 * Global search. For now it only jumps between pages; artist and album
 * results join the list once the Library endpoints land.
 */
export function SearchPalette() {
  const [open, setOpen] = useState(false)
  const navigate = useNavigate()

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === 'k' && (e.metaKey || e.ctrlKey)) {
        e.preventDefault()
        setOpen((o) => !o)
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

  return (
    <>
      <button
        type="button"
        onClick={() => setOpen(true)}
        className="flex h-8 w-full max-w-sm items-center gap-2 rounded-md border border-input bg-background/60 px-2.5 text-sm text-muted-foreground transition-colors hover:bg-accent hover:text-accent-foreground focus-visible:ring-[3px] focus-visible:ring-ring/50 focus-visible:outline-none"
      >
        <SearchIcon className="size-4" />
        <span className="flex-1 text-left">Search artists and albums</span>
        <kbd className="pointer-events-none hidden rounded border bg-muted px-1.5 font-sans text-[0.7rem] text-muted-foreground sm:inline-block">
          Ctrl K
        </kbd>
      </button>
      <CommandDialog open={open} onOpenChange={setOpen} title="Search" description="Search coda">
        <Command>
          <CommandInput placeholder="Search artists and albums…" />
          <CommandList>
            <CommandEmpty>Artist and album search arrives with the Library page.</CommandEmpty>
            <CommandGroup heading="Go to">
              {NAV.map((item) => (
                <CommandItem
                  key={item.to}
                  onSelect={() => {
                    setOpen(false)
                    void navigate({ to: item.to })
                  }}
                >
                  <item.icon />
                  {item.label}
                </CommandItem>
              ))}
            </CommandGroup>
          </CommandList>
        </Command>
      </CommandDialog>
    </>
  )
}

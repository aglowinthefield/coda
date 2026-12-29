import { useEffect, useMemo, useState } from 'react'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { CheckIcon, MinusIcon, Trash2Icon, XIcon } from 'lucide-react'
import {
  api,
  type Album,
  type BulkTab,
  type AlbumRelease,
  type Candidate,
  type ImportItem,
  type ImportResult,
  type ImportTab,
} from '@/api'
import { AnsiText } from '@/components/ansi-text'
import { MessageRow, SkeletonRows, TableFrame } from '@/components/data-table-frame'
import { PageHeader } from '@/components/page-header'
import { Pager } from '@/components/pager'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { LibraryCopies } from '@/components/album/library-copies'
import { Input } from '@/components/ui/input'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { useDeleteFolder, useDeleteTab, useImportAs, useImports } from '@/hooks/use-imports'
import { formatBytes, formatDuration, relativeTime } from '@/lib/format'
import { cn } from '@/lib/utils'

const COLUMNS = 5
const PER_PAGE = 50

const TABS: { tab: ImportTab; label: string }[] = [
  { tab: 'all', label: 'All' },
  { tab: 'imported', label: 'Imported' },
  { tab: 'owned', label: 'Already owned' },
  { tab: 'refused', label: 'Refused' },
  { tab: 'incomplete', label: 'Incomplete' },
  { tab: 'duplicate', label: 'Duplicate' },
  { tab: 'leftover', label: 'Leftover folders' },
]

const RESULT: Record<ImportResult, { label: string; className: string }> = {
  imported: { label: 'Imported', className: 'text-state-owned border-state-owned/25 bg-state-owned/12' },
  owned: { label: 'Already owned', className: 'text-state-paused border-state-paused/25 bg-state-paused/12' },
  refused: { label: 'Refused', className: 'text-destructive border-destructive/30 bg-destructive/10' },
  duplicate: {
    label: 'Duplicate',
    className: 'text-state-candidates border-state-candidates/25 bg-state-candidates/12',
  },
  incomplete: {
    label: 'Incomplete',
    className: 'text-state-searching border-state-searching/25 bg-state-searching/12',
  },
  waiting: {
    label: 'Waiting',
    className: 'text-state-handed-off border-state-handed-off/25 bg-state-handed-off/12',
  },
}

function ResultBadge({ result }: { result: ImportResult }) {
  const r = RESULT[result]
  return (
    <Badge variant="outline" className={r.className}>
      {r.label}
    </Badge>
  )
}

/**
 * What became of the folder, and for a refusal the likeliest reason.
 * `matched` is the release coda's scorer picked, when the album has loaded.
 */
function explain(item: ImportItem, matched?: AlbumRelease): string {
  switch (item.result) {
    case 'waiting':
      return `Waiting for ${item.importer ?? 'the importer'}.`
    case 'imported':
      if (!item.leftover) return 'In the library.'
      return item.folder_bytes === 0
        ? 'In the library. Its download folder is empty.'
        : 'In the library. Only non-audio files are left in the folder.'
    case 'owned':
      return 'beets already has this album, so it skipped this copy.'
    case 'duplicate':
      return 'beets matched it, then skipped it: the library already has an album with the same artist and title. Replace that copy, keep both, or delete this folder.'
    case 'incomplete':
      return `Only ${item.audio_files} of the ${item.listed_audio_files} audio files the grab listed arrived. Delete the folder and grab it again.`
    case 'refused': {
      if (item.outcome === 'failed') return 'beets refused it.'
      const want = matched?.track_count
      // A partial download can't match any release; forcing one won't help.
      if (want != null && item.audio_files < want) {
        return `Only ${item.audio_files} of the ${want} tracks on coda's match are here, so beets could not match it. Delete the folder and grab it again.`
      }
      // betanin answers 200 even when beets skips the album, so a refusal it
      // "accepted" is almost always beets finding no confident match.
      if (item.importer === 'betanin') {
        return 'beets skipped it, most likely because it found no confident match, and betanin reported success anyway. Import it as a release below to force that match.'
      }
      return `${item.importer ?? 'The importer'} took it, but nothing reached the library and the files are still here.`
    }
  }
}

const isEditable = (el: EventTarget | null) =>
  el instanceof HTMLElement && (el.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(el.tagName))

export function Imports() {
  const [tab, setTab] = useState<ImportTab>('refused')
  const [page, setPage] = useState(1)
  const [selectedId, setSelectedId] = useState<number | null>(null)
  const [confirming, setConfirming] = useState<BulkTab | null>(null)
  const imports = useImports(tab, page)
  const deleteAll = useDeleteTab()
  // Otherwise the dialog would reopen by itself on recovery, for a new list.
  if (imports.isError && confirming) setConfirming(null)
  // A failed refresh keeps the last rows in the cache. Hide them: they may no
  // longer match the disk, and they offer to delete folders.
  const data = imports.isError ? undefined : imports.data
  const rows = useMemo(() => data?.rows ?? [], [data])
  const selected = rows.find((r) => r.handoff_id === selectedId) ?? rows[0]
  const pages = Math.max(1, Math.ceil((data?.total ?? 0) / PER_PAGE))
  // The Incomplete tab offers to delete its folders; every other tab offers
  // the leftovers, wherever you are.
  const bulk: BulkTab | null =
    tab === 'incomplete' ? (data?.counts.incomplete ? 'incomplete' : null) : data?.counts.leftover ? 'leftover' : null

  // J and K walk the table, like a mail list.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (isEditable(e.target) || e.metaKey || e.ctrlKey || e.altKey) return
      if (e.key !== 'j' && e.key !== 'k') return
      const i = rows.findIndex((r) => r.handoff_id === selected?.handoff_id)
      const next = rows[Math.min(rows.length - 1, Math.max(0, i + (e.key === 'j' ? 1 : -1)))]
      if (next) setSelectedId(next.handoff_id)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [rows, selected])

  const count = (t: ImportTab) => data?.counts[t]
  return (
    <section className="mx-auto max-w-6xl">
      <PageHeader title="Imports" />
      <Tabs
        value={tab}
        onValueChange={(v) => {
          setTab(v as ImportTab)
          setPage(1)
          setSelectedId(null)
          setConfirming(null)
        }}
      >
        <div className="overflow-x-auto">
          <TabsList aria-label="Result">
            {TABS.map(({ tab: t, label }) => (
              <TabsTrigger key={t} value={t} className="px-2.5">
                {label}
                {count(t) != null && (
                  <span className="text-muted-foreground tabular-nums">{count(t)!.toLocaleString()}</span>
                )}
              </TabsTrigger>
            ))}
          </TabsList>
        </div>
      </Tabs>

      {data && bulk && (
        <div className="mt-3 flex flex-wrap items-center gap-3 rounded-lg bg-muted px-3 py-2 text-sm">
          {bulk === 'leftover' ? (
            <span>
              <b className="tabular-nums">{data.counts.leftover.toLocaleString()}</b> folders on disk with nothing left
              to import, <b className="tabular-nums">{formatBytes(data.leftover_bytes)}</b>
            </span>
          ) : (
            <span>
              <b className="tabular-nums">{data.counts.incomplete.toLocaleString()}</b> partial downloads beets did not
              import
            </span>
          )}
          <Button
            variant="outline"
            size="sm"
            className="ml-auto text-destructive"
            disabled={deleteAll.isPending}
            onClick={() => setConfirming(bulk)}
          >
            <Trash2Icon />
            Delete all {data.counts[bulk].toLocaleString()}
          </Button>
        </div>
      )}

      <div className="mt-3 grid items-start gap-4 lg:grid-cols-[1fr_360px]">
        <div>
          <TableFrame>
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead className="w-28">Result</TableHead>
                  <TableHead>Album</TableHead>
                  <TableHead className="w-[30%]">Artist</TableHead>
                  <TableHead className="w-24 text-right">On disk</TableHead>
                  <TableHead className="w-28">When</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {imports.isPending && <SkeletonRows columns={COLUMNS} />}
                {imports.isError && (
                  <MessageRow columns={COLUMNS}>
                    <span role="alert" className="whitespace-normal text-destructive">
                      {imports.error.message}
                    </span>
                  </MessageRow>
                )}
                {data?.rows.length === 0 && <MessageRow columns={COLUMNS}>Nothing here.</MessageRow>}
                {rows.map((item) => (
                  <TableRow
                    key={item.handoff_id}
                    aria-selected={item.handoff_id === selected?.handoff_id}
                    onClick={() => setSelectedId(item.handoff_id)}
                    className={cn(
                      'cursor-default',
                      item.handoff_id === selected?.handoff_id && 'bg-primary/10 hover:bg-primary/10',
                    )}
                  >
                    <TableCell>
                      <ResultBadge result={item.result} />
                    </TableCell>
                    <TableCell className="max-w-0 truncate font-medium" title={item.title ?? item.folder}>
                      {item.title ?? item.folder}
                    </TableCell>
                    <TableCell className="max-w-0 truncate text-muted-foreground" title={item.artist ?? undefined}>
                      {item.artist}
                    </TableCell>
                    <TableCell className="text-right text-muted-foreground tabular-nums">
                      {item.folder_bytes != null ? formatBytes(item.folder_bytes) : 'Gone'}
                    </TableCell>
                    <TableCell
                      className="text-muted-foreground tabular-nums"
                      title={new Date(item.at).toLocaleString()}
                    >
                      {relativeTime(item.at)}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </TableFrame>
          <div className="mt-3 flex items-center justify-between gap-2 text-sm text-muted-foreground tabular-nums">
            <span>
              {data && `${data.total.toLocaleString()} ${data.total === 1 ? 'hand-off' : 'hand-offs'}`}
              <span className="ml-3 hidden text-xs sm:inline">
                <kbd className="rounded border px-1 font-mono">J</kbd>{' '}
                <kbd className="rounded border px-1 font-mono">K</kbd> next and previous
              </span>
            </span>
            <Pager
              page={page}
              pages={pages}
              onPage={(p) => {
                setPage(p)
                setSelectedId(null)
              }}
              className=""
            />
          </div>
        </div>
        {selected ? <DetailPane key={selected.handoff_id} item={selected} /> : null}
      </div>

      <Dialog open={bulk != null && confirming === bulk} onOpenChange={(open) => !open && setConfirming(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>
              Delete {bulk && data?.counts[bulk].toLocaleString()} {bulk === 'incomplete' ? 'incomplete' : 'leftover'}{' '}
              folders?
            </DialogTitle>
            <DialogDescription>
              {bulk === 'incomplete' ? (
                <>Each is missing audio files its grab listed. This can't be undone.</>
              ) : (
                <>
                  Each holds an album beets already has, or only the artwork and logs an import left behind. This frees{' '}
                  {data && formatBytes(data.leftover_bytes)} and can't be undone.
                </>
              )}
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <DialogClose asChild>
              <Button variant="outline">Cancel</Button>
            </DialogClose>
            <Button
              variant="destructive"
              disabled={deleteAll.isPending}
              onClick={() => bulk && deleteAll.mutate(bulk, { onSettled: () => setConfirming(null) })}
            >
              {deleteAll.isPending ? 'Deleting…' : 'Delete folders'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </section>
  )
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

/** The candidate this hand-off's grab downloaded: its Soulseek file list. */
function grabbedCandidate(album: Album | undefined, grabId: number): Candidate | undefined {
  const id = album?.grabs.find((g) => g.id === grabId)?.candidate_id
  return album?.attempts.flatMap((a) => a.candidates).find((c) => c.id === id)
}

const baseName = (path: string) => path.split(/[\\/]/).pop() ?? path

/**
 * The chosen release's tracks beside the files the grab listed, paired in
 * file-name order, so a person can see whether the folder is that release.
 * A listed file that is not in the folder now never arrived; audio in the
 * folder that the listing lacks is an extra row. Lengths come from the
 * listing, since slskd reports them and the disk does not.
 */
function FolderVsRelease({ album, listed, onDisk }: { album: Album; listed: Candidate['files']; onDisk: string[] }) {
  const tracks = album.tracklist.tracks
  const here = new Set(onDisk.map(baseName))
  // slskd only reports a length for audio files.
  const audio = listed
    .filter((f) => f.length != null)
    .map((f) => ({ name: baseName(f.filename), length: f.length, arrived: here.has(baseName(f.filename)) }))
    .sort((a, b) => a.name.localeCompare(b.name))
  const known = new Set(audio.map((f) => f.name))
  const extra = onDisk
    .map(baseName)
    .filter((n) => !known.has(n))
    .map((name) => ({ name, length: null, arrived: true }))
  const files = [...audio, ...extra]
  const rows = Math.max(tracks.length, files.length)
  return (
    <div>
      <div className="mb-1 text-xs text-muted-foreground">Release tracks against the files in the folder</div>
      <ol className="max-h-72 overflow-auto rounded-md border text-xs">
        {Array.from({ length: rows }, (_, i) => {
          const t = tracks[i]
          const f = files[i]
          const measured = t?.length_ms != null && f?.length != null
          const off = measured && Math.abs(f.length! - t.length_ms! / 1000) > 5
          return (
            <li key={i} className="grid grid-cols-[1rem_1.75rem_1fr_auto] gap-x-2 border-b px-2 py-1 last:border-b-0">
              {!t || !f?.arrived || off ? (
                <XIcon className="mt-0.5 size-3.5 text-destructive" aria-label="Does not match" />
              ) : measured ? (
                <CheckIcon className="mt-0.5 size-3.5 text-state-owned" aria-label="Matches" />
              ) : (
                <MinusIcon className="mt-0.5 size-3.5 text-muted-foreground" aria-label="No length to compare" />
              )}
              <span className="text-right text-muted-foreground tabular-nums">{t?.number}</span>
              <span className="min-w-0">
                <span className={cn('block truncate', !t && 'text-destructive')}>{t ? t.title : 'Extra file'}</span>
                <span
                  className={cn('block truncate', f?.arrived ? 'text-muted-foreground' : 'text-destructive')}
                  title={f?.name}
                >
                  {!f ? 'No file' : f.arrived ? f.name : `Never arrived: ${f.name}`}
                </span>
              </span>
              <span className="text-right text-muted-foreground tabular-nums">
                <span className="block">{formatDuration(t?.length_ms)}</span>
                <span className={cn('block', off && 'text-destructive')}>
                  {f?.length != null && formatDuration(f.length * 1000)}
                </span>
              </span>
            </li>
          )
        })}
      </ol>
    </div>
  )
}

/** Cover Art Archive's front image for the release; hidden when it has none. */
function Cover({ release, rgMbid }: { release: string; rgMbid: string }) {
  const [missing, setMissing] = useState<string | null>(null)
  const src = UUID.test(release)
    ? `https://coverartarchive.org/release/${release}/front-250`
    : `https://coverartarchive.org/release-group/${rgMbid}/front-250`
  if (missing === src) return null
  return (
    <img
      src={src}
      alt=""
      loading="lazy"
      onError={() => setMissing(src)}
      className="size-16 shrink-0 rounded-md border bg-muted object-cover"
    />
  )
}

function DetailPane({ item }: { item: ImportItem }) {
  const [release, setRelease] = useState(item.release_mbid ?? '')
  const [typed, setTyped] = useState('')
  const custom = release === 'custom'
  const chosen = custom ? typed.trim() : release
  // The tracklist follows the release picked below, so each choice can be
  // checked against the files before importing as it.
  const listed = UUID.test(chosen) ? chosen : undefined
  const album = useQuery({
    queryKey: ['album', item.rg_mbid, listed],
    queryFn: () => api.album(item.rg_mbid, listed),
    placeholderData: keepPreviousData,
  })
  const candidate = grabbedCandidate(album.data, item.grab_id)
  const importAs = useImportAs()
  const deleteFolder = useDeleteFolder()
  const [confirmDelete, setConfirmDelete] = useState(false)
  // A partial download can still be imported, as a person's call.
  const duplicate = item.result === 'duplicate'
  const needsYou = item.result === 'refused' || item.result === 'incomplete' || duplicate
  const canImport = needsYou && UUID.test(chosen)
  const [confirmReplace, setConfirmReplace] = useState(false)
  const inLibrary = album.data?.library ?? []

  // Enter imports from anywhere on the page, not only from inside the pane:
  // after clicking a table row (or J/K), focus is on the body. Buttons, links
  // and dialogs keep Enter for themselves.
  const { mutate: importAsMutate, isPending: importing } = importAs
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // A plain import of a duplicate is skipped again; it takes a choice.
      if (e.key !== 'Enter' || !canImport || duplicate || importing || e.metaKey || e.ctrlKey || e.altKey) return
      if (e.target instanceof Element && e.target.closest('button, a, textarea, [role="dialog"]')) return
      e.preventDefault()
      importAsMutate({ handoffId: item.handoff_id, releaseMbid: chosen })
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [canImport, duplicate, importing, importAsMutate, item.handoff_id, chosen])

  return (
    <aside
      className="flex flex-col gap-3 rounded-lg border bg-card p-4 lg:sticky lg:top-4"
      aria-label="Selected import"
    >
      <div className="flex gap-3">
        <Cover release={chosen} rgMbid={item.rg_mbid} />
        <div className="min-w-0">
          <h2 className="font-heading text-base font-semibold">
            <Link
              to="/album/$rgMbid"
              params={{ rgMbid: item.rg_mbid }}
              className="hover:text-primary hover:underline underline-offset-4"
            >
              {item.title ?? item.folder}
            </Link>
          </h2>
          <p className="text-xs text-muted-foreground">
            {item.artist && `${item.artist} · `}grab {item.grab_id} from {item.peer}
            {item.folder_bytes != null && ` · ${item.audio_files} audio files, ${formatBytes(item.folder_bytes)}`}
          </p>
          <p className="truncate font-mono text-xs text-muted-foreground" title={item.folder}>
            {item.folder}
          </p>
        </div>
      </div>

      <p className="text-sm">
        {explain(
          item,
          album.data?.releases.find((r) => r.mbid === item.release_mbid),
        )}
      </p>

      {item.result === 'imported' && inLibrary.length > 0 && (
        <ul className="flex flex-col gap-1 text-sm">
          {inLibrary.map((a) => (
            <li key={a.beets_id}>
              beets album {a.beets_id}, {a.track_count} tracks
              {a.path && (
                <div className="truncate font-mono text-xs text-muted-foreground" title={a.path}>
                  {a.path}
                </div>
              )}
            </li>
          ))}
        </ul>
      )}

      {duplicate && (
        <div>
          <div className="mb-1 text-xs text-muted-foreground">Already in the library</div>
          <LibraryCopies copies={item.library_albums} />
        </div>
      )}

      {/* betanin answers every hand-off with "HTTP 200: null"; only a refusal or
          beets' own output (the command importer) says anything. */}
      {item.detail && (item.outcome === 'failed' || item.importer === 'command') && (
        <div>
          <div className="mb-1 text-xs text-muted-foreground">{item.importer ?? 'The importer'} said</div>
          <pre className="max-h-48 overflow-auto rounded-md bg-muted px-2.5 py-2 font-mono text-xs whitespace-pre-wrap">
            <AnsiText>{item.detail}</AnsiText>
          </pre>
        </div>
      )}

      {needsYou && (
        <fieldset>
          <legend className="mb-1 text-xs text-muted-foreground">Import as</legend>
          {album.isPending && <Skeleton className="h-24 w-full" />}
          <div className="flex max-h-72 flex-col gap-1 overflow-auto">
            {album.data?.releases.map((r) => (
              <label
                key={r.mbid}
                className={cn(
                  'grid grid-cols-[16px_1fr] items-center gap-2 rounded-md border px-2 py-1.5 text-sm',
                  release === r.mbid && 'border-primary',
                )}
              >
                <input type="radio" name="release" checked={release === r.mbid} onChange={() => setRelease(r.mbid)} />
                <span>
                  {[r.format, r.date, r.country, r.track_count != null && `${r.track_count} tracks`]
                    .filter(Boolean)
                    .join(', ')}
                  {r.mbid === item.release_mbid && (
                    <span className="block text-xs text-muted-foreground">
                      {item.release_chosen ? 'chosen here' : "coda's match"}
                    </span>
                  )}
                </span>
              </label>
            ))}
            <label
              className={cn(
                'grid grid-cols-[16px_1fr] items-center gap-2 rounded-md border px-2 py-1.5 text-sm',
                custom && 'border-primary',
              )}
            >
              <input type="radio" name="release" checked={custom} onChange={() => setRelease('custom')} />
              {custom ? (
                <Input
                  autoFocus
                  value={typed}
                  onChange={(e) => setTyped(e.target.value)}
                  placeholder="MusicBrainz release ID"
                  className="h-7 font-mono text-xs"
                  aria-label="MusicBrainz release ID"
                />
              ) : (
                <span>Another release ID</span>
              )}
            </label>
          </div>
        </fieldset>
      )}

      {needsYou && album.data && candidate && (
        <FolderVsRelease album={album.data} listed={candidate.files} onDisk={item.audio_names} />
      )}

      <div className="flex flex-wrap gap-2">
        {duplicate && (
          <>
            <Button
              size="sm"
              variant="destructive"
              // The copy shown was found by this album's names; another
              // group's release could make beets remove a different one.
              disabled={!canImport || custom || importAs.isPending}
              title={custom ? "Replace needs one of this album's own releases" : undefined}
              onClick={() => setConfirmReplace(true)}
            >
              Replace library copy
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={!canImport || importAs.isPending}
              onClick={() =>
                importAs.mutate({ handoffId: item.handoff_id, releaseMbid: chosen, duplicateAction: 'keep' })
              }
            >
              Keep both
            </Button>
          </>
        )}
        {needsYou && !duplicate && (
          <Button
            size="sm"
            disabled={!canImport || importAs.isPending}
            onClick={() => importAs.mutate({ handoffId: item.handoff_id, releaseMbid: chosen })}
            title="Import (Enter)"
          >
            Import
            <kbd className="rounded border border-current/30 px-1 font-mono text-[10px]">↵</kbd>
          </Button>
        )}
        {item.folder_bytes != null && item.result !== 'waiting' && (
          <Button
            variant="outline"
            size="sm"
            className="text-destructive"
            disabled={deleteFolder.isPending}
            onClick={() => setConfirmDelete(true)}
          >
            <Trash2Icon />
            Delete folder
          </Button>
        )}
      </div>

      <Dialog open={confirmReplace} onOpenChange={setConfirmReplace}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Replace the library copy?</DialogTitle>
            <DialogDescription>
              beets deletes{' '}
              {item.library_albums
                .map((a) => `${a.albumartist} – ${a.album} (${a.track_count} tracks${a.path ? `, ${a.path}` : ''})`)
                .join(' and ')}{' '}
              and imports this download in its place. This can't be undone.
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <DialogClose asChild>
              <Button variant="outline">Cancel</Button>
            </DialogClose>
            <Button
              variant="destructive"
              disabled={importAs.isPending}
              onClick={() =>
                importAs.mutate(
                  { handoffId: item.handoff_id, releaseMbid: chosen, duplicateAction: 'remove' },
                  { onSettled: () => setConfirmReplace(false) },
                )
              }
            >
              Replace
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={confirmDelete} onOpenChange={setConfirmDelete}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Delete this folder?</DialogTitle>
            <DialogDescription>
              {item.audio_files > 0
                ? `Its ${item.audio_files} audio files go too.`
                : 'Only non-audio files are left in it.'}{' '}
              {item.folder_bytes != null && `${formatBytes(item.folder_bytes)}. `}This can't be undone.
            </DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <DialogClose asChild>
              <Button variant="outline">Cancel</Button>
            </DialogClose>
            <Button
              variant="destructive"
              disabled={deleteFolder.isPending}
              onClick={() => deleteFolder.mutate(item.handoff_id, { onSettled: () => setConfirmDelete(false) })}
            >
              {deleteFolder.isPending ? 'Deleting…' : 'Delete folder'}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </aside>
  )
}

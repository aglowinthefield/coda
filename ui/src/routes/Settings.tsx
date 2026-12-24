import { useState, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { toast } from 'sonner'
import {
  api,
  type DepHealth,
  type HealthOut,
  type ImporterCheck,
  type ImporterSettings,
  type ImporterSettingsIn,
} from '@/api'
import { PageHeader } from '@/components/page-header'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { cn } from '@/lib/utils'

export function Settings() {
  return (
    <div className="flex max-w-3xl flex-col gap-6">
      <PageHeader
        title="Settings"
        description="A value saved here overrides .env. Anything you haven't saved comes from .env."
      />
      <ImporterCard />
      <AcquisitionCard />
      <ConnectionsCard />
    </div>
  )
}

// ------------------------------------------------------------------ importer

type FieldName = 'kind' | 'url' | 'path_map' | 'operation'

/** A field the form will save (`override`) or leave to .env. */
interface FieldState {
  value: string
  override: boolean
}

type Form = Record<FieldName, FieldState>

const FIELDS: FieldName[] = ['kind', 'url', 'path_map', 'operation']

function formFrom(s: ImporterSettings): Form {
  const f = (name: FieldName): FieldState => ({
    value: s[name].value ?? '',
    override: s[name].source === 'saved',
  })
  return { kind: f('kind'), url: f('url'), path_map: f('path_map'), operation: f('operation') }
}

const KIND_HELP: Record<string, string> = {
  none: 'Finished downloads wait on the Activity page until you import them yourself.',
  betanin: 'coda posts each finished folder to betanin, which runs beets on it.',
  wrtag: 'coda posts each finished folder to wrtagweb.',
  webhook: 'coda posts a JSON description of each finished folder to a URL of yours.',
  command: 'coda runs a program on each finished folder.',
}

function ImporterCard() {
  const settings = useQuery({ queryKey: ['importer-settings'], queryFn: api.importerSettings })
  if (!settings.data) {
    return (
      <Section title="Importer">
        <Skeleton className="h-40 w-full" />
      </Section>
    )
  }
  return <ImporterForm s={settings.data} />
}

function ImporterForm({ s }: { s: ImporterSettings }) {
  const queryClient = useQueryClient()
  const [form, setForm] = useState<Form>(() => formFrom(s))
  const [apiKey, setApiKey] = useState('')
  const [clearKey, setClearKey] = useState(false)
  const [check, setCheck] = useState<ImporterCheck | null>(null)

  const body = (): ImporterSettingsIn => {
    const out: ImporterSettingsIn = { clear_api_key: clearKey }
    for (const name of FIELDS) out[name] = form[name].override ? form[name].value : null
    if (apiKey.trim()) out.api_key = apiKey
    return out
  }

  const save = useMutation({
    mutationFn: () => api.saveImporterSettings(body()),
    onSuccess: (saved) => {
      queryClient.setQueryData(['importer-settings'], saved)
      void queryClient.invalidateQueries({ queryKey: ['health'] })
      setForm(formFrom(saved))
      setApiKey('')
      setClearKey(false)
      toast.success(saved.active === 'none' ? 'Saved. Hand-off is off.' : `Saved. Handing off to ${saved.active}.`)
    },
  })
  const test = useMutation({
    mutationFn: () => api.testImporterSettings(body()),
    onSuccess: setCheck,
    onError: (e: Error) => setCheck({ status: 'failed', message: e.message }),
  })

  const kind = form.kind.value || 'none'
  const set = (name: FieldName, value: string) => {
    setForm({ ...form, [name]: { value, override: true } })
    setCheck(null)
  }
  const reset = (name: FieldName) => {
    setForm({ ...form, [name]: { value: s[name].env ?? '', override: false } })
    setCheck(null)
  }
  const resetLabel = (name: FieldName) => (s[name].env != null ? 'Use .env value' : 'Clear')
  const sourceOf = (name: FieldName) => (form[name].override ? 'saved' : s[name].env != null ? 'env' : 'unset')
  const kinds = kind === 'command' ? [...s.kinds, 'command'] : s.kinds
  const needsUrl = kind !== 'none' && kind !== 'command'
  const keyLabel = kind === 'wrtag' ? 'Password' : 'API key'
  const keySource = clearKey ? (s.api_key.env_set ? 'env' : 'unset') : apiKey.trim() ? 'saved' : s.api_key.source

  return (
    <Section title="Importer" description="Who takes a finished album folder. coda never writes your library itself.">
      <div className="flex flex-col gap-5">
        <Field
          label="Importer"
          source={sourceOf('kind')}
          onReset={form.kind.override ? () => reset('kind') : undefined}
          resetLabel={resetLabel('kind')}
        >
          <Select value={kind} onValueChange={(v) => set('kind', v)}>
            <SelectTrigger className="w-48">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {kinds.map((k) => (
                <SelectItem key={k} value={k} disabled={k === 'command'}>
                  {k === 'command' ? 'command (.env only)' : k}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <p className="text-xs text-muted-foreground">
            {KIND_HELP[kind]}
            {kind === 'command' && s.command && (
              <>
                {' '}
                Runs <code>{s.command}</code>.
              </>
            )}
          </p>
          {kind !== 'command' && (
            <p className="text-xs text-muted-foreground">
              A command importer can only be set with <code>CODA_IMPORTER=command</code> in .env.
            </p>
          )}
        </Field>

        {needsUrl && (
          <Field
            label="URL"
            source={sourceOf('url')}
            onReset={form.url.override ? () => reset('url') : undefined}
            resetLabel={resetLabel('url')}
          >
            <Input
              value={form.url.value}
              placeholder={kind === 'betanin' ? 'http://localhost:9393' : 'http://…'}
              onChange={(e) => set('url', e.target.value)}
            />
          </Field>
        )}

        {needsUrl && (
          <Field
            label={keyLabel}
            source={keySource}
            onReset={s.api_key.source === 'saved' && !clearKey && !apiKey ? () => setClearKey(true) : undefined}
            resetLabel={s.api_key.env_set ? 'Use .env key' : 'Remove'}
          >
            <Input
              type="password"
              autoComplete="off"
              value={apiKey}
              placeholder={
                clearKey
                  ? s.api_key.env_set
                    ? 'Will use the key from .env'
                    : 'Will be removed'
                  : s.api_key.set
                    ? 'Set. Type a new one to replace it.'
                    : 'Not set'
              }
              onChange={(e) => {
                setApiKey(e.target.value)
                setClearKey(false)
                setCheck(null)
              }}
            />
            <p className="text-xs text-muted-foreground">
              Stored in coda.db and its backups. coda never sends it back to this page.
            </p>
          </Field>
        )}

        {kind === 'wrtag' && (
          <Field
            label="Operation"
            source={sourceOf('operation')}
            onReset={form.operation.override ? () => reset('operation') : undefined}
            resetLabel={resetLabel('operation')}
          >
            <Select value={form.operation.value || 'copy'} onValueChange={(v) => set('operation', v)}>
              <SelectTrigger className="w-48">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {['copy', 'move', 'reflink'].map((op) => (
                  <SelectItem key={op} value={op}>
                    {op}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Field>
        )}

        {kind !== 'none' && (
          <Field
            label="Path map"
            source={sourceOf('path_map')}
            onReset={form.path_map.override ? () => reset('path_map') : undefined}
            resetLabel={resetLabel('path_map')}
          >
            <Input
              value={form.path_map.value}
              placeholder="/downloads:/slsk-downloads"
              onChange={(e) => set('path_map', e.target.value)}
            />
            <p className="text-xs text-muted-foreground">
              <code>from:to</code>. slskd's download folder, then the same folder as the importer sees it. Leave empty
              when both see the same path.
            </p>
          </Field>
        )}

        {s.error && <p className="text-sm text-destructive">Hand-off is off: {s.error}</p>}
        {save.error && <p className="text-sm text-destructive">{save.error.message.replace(/^\d+: /, '')}</p>}
        {check && (
          <p
            className={cn(
              'text-sm',
              check.status === 'ok' && 'text-state-owned',
              check.status === 'failed' && 'text-destructive',
              check.status === 'unchecked' && 'text-muted-foreground',
            )}
          >
            {check.message.replace(/^\d+: /, '')}
          </p>
        )}

        <div className="flex items-center gap-2">
          <Button onClick={() => save.mutate()} disabled={save.isPending}>
            {save.isPending ? 'Saving…' : 'Save'}
          </Button>
          <Button variant="outline" onClick={() => test.mutate()} disabled={test.isPending || kind === 'none'}>
            {test.isPending ? 'Testing…' : 'Test'}
          </Button>
          <span className="ml-auto text-xs text-muted-foreground">
            In use now: <span className="font-medium text-foreground">{s.active}</span>
          </span>
        </div>
      </div>
    </Section>
  )
}

// --------------------------------------------------------------- acquisition

function AcquisitionCard() {
  const queryClient = useQueryClient()
  const acquisition = useQuery({ queryKey: ['acquisition'], queryFn: api.acquisition })
  const floor = useQuery({ queryKey: ['auto-grab-floor'], queryFn: api.autoGrabFloor })
  const [floorText, setFloorText] = useState<string | null>(null)
  const limits = useQuery({ queryKey: ['auto-grab-limits'], queryFn: api.autoGrabLimits })
  const [activeText, setActiveText] = useState<string | null>(null)
  const [dayText, setDayText] = useState<string | null>(null)
  const saveLimits = useMutation({
    mutationFn: api.setAutoGrabLimits,
    onSuccess: (out) => {
      queryClient.setQueryData(['auto-grab-limits'], out)
      setActiveText(null)
      setDayText(null)
      toast.success('Auto-grab limits saved')
    },
    onError: (e: Error) => toast.error(e.message),
  })

  const pause = useMutation({
    mutationFn: api.setAcquisitionPaused,
    onSuccess: (out) => {
      queryClient.setQueryData(['acquisition'], out)
      void queryClient.invalidateQueries({ queryKey: ['status'] })
    },
    onError: (e: Error) => toast.error(e.message),
  })
  const saveFloor = useMutation({
    mutationFn: api.setAutoGrabFloor,
    onSuccess: (out) => {
      queryClient.setQueryData(['auto-grab-floor'], out)
      setFloorText(null)
      toast.success('Auto-grab score saved')
    },
    onError: (e: Error) => toast.error(e.message),
  })

  const current = floor.data?.auto_grab_floor
  const text = floorText ?? (current != null ? String(current) : '')
  const parsed = Number(text)
  const valid = text.trim() !== '' && Number.isFinite(parsed) && parsed >= 0
  // Blank is no limit.
  const wholeNumber = (t: string) => t.trim() === '' || (Number.isInteger(Number(t)) && Number(t) >= 0)
  const toLimit = (t: string) => (t.trim() === '' ? null : Number(t))
  const activeNow = activeText ?? String(limits.data?.max_active_grabs ?? '')
  const dayNow = dayText ?? String(limits.data?.max_auto_grabs_per_day ?? '')
  const limitsValid = wholeNumber(activeNow) && wholeNumber(dayNow)
  const limitsChanged =
    toLimit(activeNow) !== limits.data?.max_active_grabs || toLimit(dayNow) !== limits.data?.max_auto_grabs_per_day

  return (
    <Section title="Acquisition">
      <div className="flex flex-col gap-5">
        <div className="flex items-start justify-between gap-4">
          <div>
            <Label htmlFor="pause-acquisition">Pause acquisition</Label>
            <p className="mt-1 text-xs text-muted-foreground">
              While paused, coda sends nothing to slskd and hands nothing to the importer.
            </p>
          </div>
          <Switch
            id="pause-acquisition"
            checked={acquisition.data?.paused ?? false}
            disabled={!acquisition.data || pause.isPending}
            onCheckedChange={(v) => pause.mutate(v)}
          />
        </div>
        {acquisition.data?.disk_space_checked === false && (
          <p className="text-sm text-destructive">
            Free disk space is not checked, so downloads start however full the disk is. To turn the check on, set{' '}
            <code>CODA_DOWNLOAD_DIR</code> in .env and restart coda.
          </p>
        )}
        <div className="flex flex-col gap-2">
          <Label htmlFor="auto-grab-floor">Auto-grab score</Label>
          <div className="flex items-center gap-2">
            <Input
              id="auto-grab-floor"
              className="w-28"
              inputMode="decimal"
              value={text}
              onChange={(e) => setFloorText(e.target.value)}
            />
            <Button
              variant="outline"
              disabled={!valid || parsed === current || saveFloor.isPending}
              onClick={() => saveFloor.mutate(parsed)}
            >
              Save
            </Button>
          </div>
          <p className="text-xs text-muted-foreground">
            coda grabs a candidate without asking when it scores at least this. Scores run from 0 to 1, so anything
            above 1 means every grab is manual.
            {current != null && current > 1 && ' Auto-grab is off.'}
          </p>
        </div>
        <div className="flex flex-col gap-2">
          <Label htmlFor="max-active-grabs">Auto-grab limits</Label>
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <Input
              id="max-active-grabs"
              className="w-20"
              inputMode="numeric"
              placeholder="none"
              value={activeNow}
              onChange={(e) => setActiveText(e.target.value)}
            />
            <span className="text-muted-foreground">downloading at once, up to</span>
            <Input
              aria-label="Auto-grabs per day"
              className="w-20"
              inputMode="numeric"
              placeholder="none"
              value={dayNow}
              onChange={(e) => setDayText(e.target.value)}
            />
            <span className="text-muted-foreground">started per 24 hours</span>
            <Button
              variant="outline"
              disabled={!limits.data || !limitsValid || !limitsChanged || saveLimits.isPending}
              onClick={() =>
                saveLimits.mutate({ max_active_grabs: toLimit(activeNow), max_auto_grabs_per_day: toLimit(dayNow) })
              }
            >
              Save
            </Button>
          </div>
          <p className="text-xs text-muted-foreground">
            Auto-grab waits when either limit is full and resumes as downloads finish. Grabs you start by hand ignore
            these. Leave a field blank for no limit; 0 stops auto-grab.
          </p>
        </div>
      </div>
    </Section>
  )
}

// --------------------------------------------------------------- connections

const CONNECTION_LABELS: Record<keyof HealthOut, string> = {
  mb: 'MusicBrainz replica',
  beets: 'beets library',
  slskd: 'slskd',
  importer: 'Importer',
}

function describe(d: DepHealth): string {
  if (d.status === 'ok') return d.latency_ms != null ? `ok, ${d.latency_ms} ms` : 'ok'
  if (d.status === 'not_configured') return 'not configured'
  return d.error ? `down: ${d.error}` : 'down'
}

function ConnectionsCard() {
  const health = useQuery({ queryKey: ['health'], queryFn: api.health, refetchInterval: 30_000, throwOnError: false })
  return (
    <Section
      title="Connections"
      description="Set in .env, because coda needs them to start. Restart coda after changing them."
    >
      {!health.data ? (
        <Skeleton className="h-24 w-full" />
      ) : (
        <ul className="flex flex-col gap-2 text-sm">
          {(Object.entries(health.data) as [keyof HealthOut, DepHealth][]).map(([name, dep]) => (
            <li key={name} className="flex items-baseline justify-between gap-4">
              <span>{CONNECTION_LABELS[name] ?? name}</span>
              <span
                className={cn(
                  'min-w-0 truncate text-right text-muted-foreground',
                  dep.status === 'down' && 'text-destructive',
                )}
                title={describe(dep)}
              >
                {describe(dep)}
              </span>
            </li>
          ))}
        </ul>
      )}
    </Section>
  )
}

// ------------------------------------------------------------------- layout

function Section({ title, description, children }: { title: string; description?: string; children: ReactNode }) {
  return (
    <Card>
      <CardHeader>
        <CardTitle>{title}</CardTitle>
        {description && <CardDescription>{description}</CardDescription>}
      </CardHeader>
      <CardContent>{children}</CardContent>
    </Card>
  )
}

function Field({
  label,
  source,
  onReset,
  resetLabel = 'Use .env value',
  children,
}: {
  label: string
  source: 'saved' | 'env' | 'unset'
  onReset?: () => void
  resetLabel?: string
  children: ReactNode
}) {
  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-center gap-2">
        <Label>{label}</Label>
        {source === 'env' && <Badge variant="outline">from .env</Badge>}
        {source === 'saved' && <Badge variant="secondary">saved here</Badge>}
        {onReset && (
          <button type="button" className="ml-auto text-xs text-muted-foreground underline" onClick={onReset}>
            {resetLabel}
          </button>
        )}
      </div>
      {children}
    </div>
  )
}

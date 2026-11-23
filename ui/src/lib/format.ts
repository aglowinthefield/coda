/** m:ss, or h:mm:ss past an hour. Empty when MusicBrainz has no length. */
export function formatDuration(ms: number | null | undefined): string {
  if (ms == null) return ''
  const total = Math.round(ms / 1000)
  const h = Math.floor(total / 3600)
  const m = Math.floor((total % 3600) / 60)
  const s = String(total % 60).padStart(2, '0')
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${s}` : `${m}:${s}`
}

/** "1986–", "1986–2003", or "" when MusicBrainz knows neither end. */
export function lifeSpan(begin?: number | null, end?: number | null): string {
  if (begin == null && end == null) return ''
  return `${begin ?? '?'}–${end ?? ''}`
}

export function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`
  const units = ['KiB', 'MiB', 'GiB']
  let v = n / 1024
  let i = 0
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024
    i++
  }
  return `${v.toFixed(v < 10 ? 1 : 0)} ${units[i]}`
}

/** beets stores bits per second; "320 kbps", or a range for VBR rips. */
export function formatBitrate(min?: number | null, max?: number | null): string {
  if (max == null) return ''
  const k = (b: number) => Math.round(b / 1000)
  return min != null && k(min) !== k(max) ? `${k(min)}–${k(max)} kbps` : `${k(max)} kbps`
}

const rtf = new Intl.RelativeTimeFormat(undefined, { numeric: 'auto' })

/** "3 hours ago" style, falling back to a date beyond a month. */
export function relativeTime(iso: string): string {
  const then = new Date(iso).getTime()
  const secs = Math.round((then - Date.now()) / 1000)
  const abs = Math.abs(secs)
  if (abs < 60) return rtf.format(secs, 'second')
  if (abs < 3600) return rtf.format(Math.round(secs / 60), 'minute')
  if (abs < 86400) return rtf.format(Math.round(secs / 3600), 'hour')
  if (abs < 86400 * 30) return rtf.format(Math.round(secs / 86400), 'day')
  return new Date(iso).toLocaleDateString()
}

export function plural(n: number, one: string, many = `${one}s`): string {
  return `${n} ${n === 1 ? one : many}`
}

/** What tells two same-named artists apart: type, area, years. */
export function artistFacts(a: {
  type?: string | null
  area?: string | null
  begin_year?: number | null
  end_year?: number | null
}) {
  return [a.type, a.area, lifeSpan(a.begin_year, a.end_year)].filter(Boolean) as string[]
}

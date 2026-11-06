import { useMemo, useState } from 'react'

export type SortDir = 'asc' | 'desc'
type SortValue = string | number | boolean | null | undefined

/** One value per row for each sortable column; define it outside the component. */
export type SortAccessors<T, K extends string> = Record<K, (row: T) => SortValue>

export interface SortState<K extends string> {
  /** Null keeps the order the rows arrived in. */
  key: K | null
  dir: SortDir
  /** Ascending, then descending, then back to the arrival order. */
  toggle: (key: K) => void
}

export function useSortState<K extends string>(initial?: { key: K; dir: SortDir }): SortState<K> {
  const [s, setS] = useState<{ key: K | null; dir: SortDir }>(initial ?? { key: null, dir: 'asc' })
  const toggle = (key: K) =>
    setS((cur) =>
      cur.key !== key
        ? { key, dir: 'asc' }
        : cur.dir === 'asc'
          ? { key, dir: 'desc' }
          : { key: null, dir: 'asc' },
    )
  return { ...s, toggle }
}

const blank = (v: SortValue) => v == null || v === ''

function compare(a: SortValue, b: SortValue): number {
  if (typeof a === 'string' && typeof b === 'string') {
    return a.localeCompare(b, undefined, { numeric: true, sensitivity: 'base' })
  }
  return Number(a) - Number(b)
}

/** Stable; rows with no value sort last whichever way the column runs. */
export function sortRows<T, K extends string>(
  rows: readonly T[],
  accessors: SortAccessors<T, K>,
  key: K | null,
  dir: SortDir,
): T[] {
  if (key === null) return [...rows]
  const get = accessors[key]
  const sign = dir === 'asc' ? 1 : -1
  return rows
    .map((row, i) => ({ row, i, v: get(row) }))
    .sort((x, y) => {
      if (blank(x.v) || blank(y.v)) return Number(blank(x.v)) - Number(blank(y.v)) || x.i - y.i
      return sign * compare(x.v, y.v) || x.i - y.i
    })
    .map((x) => x.row)
}

/** Sorts `rows` by the clicked header. */
export function useSorted<T, K extends string>(
  rows: readonly T[] | undefined,
  accessors: SortAccessors<T, K>,
  initial?: { key: K; dir: SortDir },
) {
  const sort = useSortState<K>(initial)
  const sorted = useMemo(
    () => (rows ? sortRows(rows, accessors, sort.key, sort.dir) : undefined),
    [rows, accessors, sort.key, sort.dir],
  )
  return { sort, rows: sorted }
}

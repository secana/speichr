const UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB']

/** Bytes in IEC units with at most one decimal: 1536 -> "1.5 KiB". */
export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  let value = bytes
  let unit = 0
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024
    unit += 1
  }
  const text = value >= 100 ? value.toFixed(0) : value.toFixed(1).replace(/\.0$/, '')
  return `${text} ${UNITS[unit]}`
}

const STEPS: [number, string][] = [
  [60 * 60 * 24 * 365, 'year'],
  [60 * 60 * 24 * 30, 'month'],
  [60 * 60 * 24, 'day'],
  [60 * 60, 'hour'],
  [60, 'min'],
]

/** "3 min ago", "just now"; a time in the future counts as now. */
export function formatRelative(iso: string, now: Date = new Date()): string {
  const seconds = Math.floor((now.getTime() - new Date(iso).getTime()) / 1000)
  if (seconds < 45) return 'just now'
  for (const [size, name] of STEPS) {
    if (seconds >= size) {
      const count = Math.floor(seconds / size)
      const plural = name === 'min' || count === 1 ? name : `${name}s`
      return `${count} ${plural} ago`
    }
  }
  return '1 min ago'
}

/** The absolute time for a title attribute: "2026-11-30 15:26 UTC". */
export function formatAbsolute(iso: string): string {
  return new Date(iso).toISOString().slice(0, 16).replace('T', ' ') + ' UTC'
}

/** Time since `startIso` as "2 d 3 h", "6 h 12 min" or "5 min". */
export function formatUptime(startIso: string, now: Date = new Date()): string {
  const total = Math.max(0, Math.floor((now.getTime() - new Date(startIso).getTime()) / 1000))
  const days = Math.floor(total / 86400)
  const hours = Math.floor((total % 86400) / 3600)
  const minutes = Math.floor((total % 3600) / 60)
  if (days > 0) return `${days} d ${hours} h`
  if (hours > 0) return `${hours} h ${minutes} min`
  return `${minutes} min`
}

export interface SplitPath {
  hash: string
  name: string
}

/** "/nix/store/<hash>-<name>" into hash and name. */
export function splitStorePath(storePath: string): SplitPath {
  const base = storePath.slice(storePath.lastIndexOf('/') + 1)
  const dash = base.indexOf('-')
  if (dash < 0) return { hash: base, name: '' }
  return { hash: base.slice(0, dash), name: base.slice(dash + 1) }
}

/** Part of `whole` as a percentage, 0 when `whole` is 0. */
export function percent(part: number, whole: number): number {
  return whole > 0 ? (part / whole) * 100 : 0
}

export function formatPercent(value: number): string {
  return `${value >= 10 || value === 0 ? value.toFixed(0) : value.toFixed(1)}%`
}

/** "1 path", "2 paths"; pass `plural` for an irregular noun. */
export function pluralize(count: number, singular: string, plural = `${singular}s`): string {
  return `${count.toLocaleString('en')} ${count === 1 ? singular : plural}`
}

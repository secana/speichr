import { describe, expect, it } from 'vitest'
import { formatAbsolute, formatBytes, formatPercent, formatRelative, formatUptime, pluralize, splitStorePath } from '../src/format'

const NOW = new Date('2026-11-30T12:00:00Z')

describe('formatBytes', () => {
  it.each([
    ['bytes', 0, '0 B'],
    ['bytes below a KiB', 1023, '1023 B'],
    ['one KiB', 1024, '1 KiB'],
    ['a fraction', 1536, '1.5 KiB'],
    ['three digits drop the decimal', 150 * 1024 * 1024, '150 MiB'],
    ['GiB', 1_668_018_320, '1.6 GiB'],
    ['TiB', 5 * 1024 ** 4, '5 TiB'],
  ])('%s', (_name, bytes, expected) => {
    expect(formatBytes(bytes)).toBe(expected)
  })
})

describe('formatRelative', () => {
  it.each([
    ['seconds', '2026-11-30T11:59:50Z', 'just now'],
    ['the future', '2026-11-30T12:05:00Z', 'just now'],
    ['a minute', '2026-11-30T11:59:00Z', '1 min ago'],
    ['minutes', '2026-11-30T11:57:00Z', '3 min ago'],
    ['an hour', '2026-11-30T11:00:00Z', '1 hour ago'],
    ['hours', '2026-11-30T07:00:00Z', '5 hours ago'],
    ['days', '2026-11-27T12:00:00Z', '3 days ago'],
    ['months', '2026-08-30T12:00:00Z', '3 months ago'],
    ['years', '2024-11-30T12:00:00Z', '2 years ago'],
  ])('%s', (_name, iso, expected) => {
    expect(formatRelative(iso, NOW)).toBe(expected)
  })
})

describe('formatAbsolute', () => {
  it('shows minutes in UTC', () => {
    expect(formatAbsolute('2026-11-30T15:26:20Z')).toBe('2026-11-30 15:26 UTC')
  })
})

describe('formatUptime', () => {
  it.each([
    ['minutes', '2026-11-30T11:55:00Z', '5 min'],
    ['hours', '2026-11-30T05:48:00Z', '6 h 12 min'],
    ['days', '2026-11-27T09:00:00Z', '3 d 3 h'],
  ])('%s', (_name, start, expected) => {
    expect(formatUptime(start, NOW)).toBe(expected)
  })
})

describe('splitStorePath', () => {
  it.each([
    ['a store path', '/nix/store/abc123-hello-2.12.1', { hash: 'abc123', name: 'hello-2.12.1' }],
    ['a bare hash', 'abc123', { hash: 'abc123', name: '' }],
  ])('%s', (_name, input, expected) => {
    expect(splitStorePath(input)).toEqual(expected)
  })
})

describe('formatPercent', () => {
  it.each([
    ['zero', 0, '0%'],
    ['one decimal below ten', 4.56, '4.6%'],
    ['whole above ten', 66.7, '67%'],
  ])('%s', (_name, value, expected) => {
    expect(formatPercent(value)).toBe(expected)
  })
})

describe('pluralize', () => {
  it.each([
    ['one', 1, 'path', undefined, '1 path'],
    ['zero', 0, 'path', undefined, '0 paths'],
    ['thousands', 1234, 'path', undefined, '1,234 paths'],
    ['irregular', 2, 'entry', 'entries', '2 entries'],
  ])('%s', (_name, count, singular, plural, expected) => {
    expect(pluralize(count, singular, plural)).toBe(expected)
  })
})

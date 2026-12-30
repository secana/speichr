import type { DeviceDetail, DeviceList, Overview, PathDetail, PathPage } from '../src/api/types'

export const HELLO = 'b4ncq2k3c0xk3kph8qg7zkd9xn5c8w1a'
export const GLIBC = 'a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6'
export const INFO_ONLY = 'c1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6'
export const UNKNOWN = 'd1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6'

export const overview: Overview = {
  version: '0.2.0',
  started_at: '2026-11-30T10:00:00Z',
  counted_since: '2026-11-29T12:00:00Z',
  store: {
    own: { paths: 12, bytes: 3_400_000 },
    upstream: { paths: 390, bytes: 21_474_836_480 },
    upstream_budget_bytes: 42_949_672_960,
    own_budget_bytes: 13_600_000,
  },
  requests: {
    narinfo: { own: 10, upstream_copy: 70, fetched: 10, miss: 10, error: 0 },
    nar: { stored: 200, fetched: 25, not_found: 1, error: 0 },
    nar_served_bytes: { own: 1000, upstream: 250_000_000 },
    authenticated_narinfo: 35,
  },
  recent_pushes: [
    {
      device: 'workstation',
      store_path: `/nix/store/${HELLO}-hello-2.12.1`,
      pushed_at: '2026-11-30T15:26:20Z',
      uploaded: { paths: 2, nar_bytes: 1_700_000 },
    },
  ],
  last_gc: null,
  last_budget_check: '2026-11-30T16:30:00Z',
  anonymous_reads: true,
}

export const devices: DeviceList = {
  counted_since: '2026-11-29T12:00:00Z',
  devices: [
    {
      id: 1,
      name: 'workstation',
      created_at: '2026-11-01T08:00:00Z',
      last_used_at: '2026-11-30T15:26:20Z',
      revoked_at: null,
      last_push_at: '2026-11-30T15:26:20Z',
      pushes: 14,
      activity: {
        uploads: { stored: 5, already_stored: 1, refused: 0, failed: 0 },
        upload_nar_bytes: 1_700_000,
        pushes: { accepted: 5, refused: 0, failed: 0 },
        downloads: { narinfo: 1234, nar: 56, nar_bytes: 3_145_728 },
      },
    },
    {
      id: 2,
      name: 'old-laptop',
      created_at: '2026-10-01T08:00:00Z',
      last_used_at: null,
      revoked_at: '2026-10-20T08:00:00Z',
      last_push_at: null,
      pushes: 0,
      activity: {
        uploads: { stored: 0, already_stored: 0, refused: 0, failed: 0 },
        upload_nar_bytes: 0,
        pushes: { accepted: 0, refused: 0, failed: 0 },
        downloads: { narinfo: 0, nar: 0, nar_bytes: 0 },
      },
    },
  ],
}

export const firstPage: PathPage = {
  paths: [
    {
      store_path: `/nix/store/${GLIBC}-glibc-2.40`,
      origin: 'upstream',
      nar_size: 30_000_000,
      file_size: 9_000_000,
      stored: true,
      created_at: '2026-11-29T08:00:00Z',
      last_access_at: '2026-11-30T15:30:00Z',
    },
  ],
  next: GLIBC,
}

export const secondPage: PathPage = {
  paths: [
    {
      store_path: `/nix/store/${HELLO}-hello-2.12.1`,
      origin: 'own',
      nar_size: 5000,
      file_size: 1200,
      stored: true,
      created_at: '2026-11-30T15:26:00Z',
      last_access_at: '2026-11-30T15:30:00Z',
    },
  ],
  next: null,
}

export const detail: PathDetail = {
  store_path: `/nix/store/${HELLO}-hello-2.12.1`,
  origin: 'own',
  stored: true,
  nar_hash: 'sha256:abc',
  nar_size: 5000,
  file_hash: 'sha256:def',
  file_size: 1200,
  compression: 'zstd',
  deriver: null,
  ca: null,
  signatures: ['speichr-1:sig'],
  created_at: '2026-11-30T15:26:00Z',
  last_access_at: '2026-11-30T15:30:00Z',
  references: [
    { store_path: `/nix/store/${GLIBC}-glibc-2.40`, known: true, stored: true },
    { store_path: `/nix/store/${INFO_ONLY}-info-only-1.0`, known: true, stored: false },
    { store_path: `/nix/store/${UNKNOWN}-unknown-1.0`, known: false, stored: false },
  ],
  referrers: [],
  pushes: [{ device: 'workstation', pushed_at: '2026-11-30T15:26:20Z' }],
}

export const deviceDetail: DeviceDetail = {
  id: 1,
  name: 'workstation',
  created_at: '2026-11-01T08:00:00Z',
  last_used_at: '2026-11-30T15:26:20Z',
  revoked_at: null,
  last_push_at: '2026-11-30T15:26:20Z',
  pushes: 14,
  activity: devices.devices[0]!.activity,
  tokens: [
    { id: 10, scope: 'write', label: 'laptop', created_at: '2026-11-01T08:00:00Z', last_used_at: '2026-11-30T15:26:20Z', revoked_at: null },
    { id: 11, scope: 'read', label: null, created_at: '2026-11-02T08:00:00Z', last_used_at: null, revoked_at: '2026-11-20T08:00:00Z' },
  ],
}

export const revokedDeviceDetail: DeviceDetail = {
  ...deviceDetail,
  id: 2,
  name: 'old-laptop',
  revoked_at: '2026-11-25T08:00:00Z',
  tokens: [{ ...deviceDetail.tokens[0]!, id: 12, revoked_at: '2026-11-25T08:00:00Z' }],
}

/** Response types of the read-only UI API below /api/v1/ui/. Times are RFC 3339 strings. */

export type Origin = 'own' | 'upstream'

export interface StoreTotals {
  paths: number
  bytes: number
}

export interface NarinfoCounts {
  own: number
  upstream_copy: number
  fetched: number
  miss: number
  error: number
}

export interface NarCounts {
  stored: number
  fetched: number
  not_found: number
  error: number
}

export interface Downloads {
  narinfo: number
  nar: number
  nar_bytes: number
}

/** Paths of a push's closure that its device uploaded and no earlier push of it brought. */
export interface PushUploads {
  paths: number
  /** Uncompressed NAR bytes, as the device sent them */
  nar_bytes: number
}

export interface RecentPush {
  device: string
  store_path: string
  pushed_at: string
  /** Null for a push recorded before uploads were counted */
  uploaded: PushUploads | null
}

export interface Overview {
  version: string
  started_at: string
  /** The start of the first run of the server that counted; the totals cover every run since */
  counted_since: string
  store: {
    own: StoreTotals
    upstream: StoreTotals
    upstream_budget_bytes: number
    own_budget_bytes: number
  }
  requests: {
    narinfo: NarinfoCounts
    nar: NarCounts
    nar_served_bytes: { own: number; upstream: number }
    /** Narinfo requests that came with a valid read token */
    authenticated_narinfo: number
  }
  recent_pushes: RecentPush[]
  last_gc: string | null
  last_budget_check: string | null
  /** Whether narinfo and NAR answer a request without a read token */
  anonymous_reads: boolean
}

export interface DeviceStats {
  id: number
  name: string
  created_at: string
  last_used_at: string | null
  revoked_at: string | null
  last_push_at: string | null
  pushes: number
  activity: {
    uploads: { stored: number; already_stored: number; refused: number; failed: number }
    upload_nar_bytes: number
    pushes: { accepted: number; refused: number; failed: number }
    downloads: Downloads
  }
}

export interface DeviceList {
  counted_since: string
  devices: DeviceStats[]
}

export interface PathSummary {
  store_path: string
  origin: Origin
  nar_size: number
  file_size: number | null
  stored: boolean
  created_at: string
  last_access_at: string
}

export interface PathPage {
  paths: PathSummary[]
  next: string | null
}

export interface PathQuery {
  q?: string
  origin?: Origin
  after?: string
  limit?: number
}

export interface PathDetail {
  store_path: string
  origin: Origin
  stored: boolean
  nar_hash: string
  nar_size: number
  file_hash: string | null
  file_size: number | null
  compression: string
  deriver: string | null
  ca: string | null
  signatures: string[]
  created_at: string
  last_access_at: string
  references: { store_path: string; known: boolean; stored: boolean }[]
  referrers: { store_path: string }[]
  pushes: { device: string; pushed_at: string }[]
}

/** The logged-in user (`speichr_api::ui::Me`). */
export interface Me {
  name: string
  display_name: string | null
  admin: boolean
  /** False for `auth.dev_user`: no stored account, so no admin tokens */
  has_account: boolean
  /** True for a login with an admin token: it creates no admin tokens */
  by_token: boolean
}

export interface LogoutAnswer {
  /** The provider's logout page, or null to stay in the UI */
  redirect: string | null
}

export type TokenScope = 'read' | 'write'

export interface TokenInfo {
  id: number
  scope: TokenScope
  label: string | null
  created_at: string
  last_used_at: string | null
  revoked_at: string | null
}

export type DeviceDetail = DeviceStats & { tokens: TokenInfo[] }

/** A token secret, shown once: the server stores only its hash. */
export interface CreatedToken {
  id: number
  scope: TokenScope
  label: string | null
  secret: string
}

export interface CreatedDevice {
  device: { id: number; name: string }
  /** The read token first, then the write token when one was asked for */
  tokens: CreatedToken[]
}

export interface AdminTokenInfo {
  id: number
  label: string | null
  created_at: string
  last_used_at: string | null
  revoked_at: string | null
}

export interface AdminTokenList {
  tokens: AdminTokenInfo[]
}

/** An admin token secret, shown once. */
export interface CreatedAdminToken {
  id: number
  label: string | null
  secret: string
}

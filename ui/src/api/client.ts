import { reactive } from 'vue'
import type {
  AdminTokenList,
  CreatedAdminToken,
  CreatedDevice,
  CreatedToken,
  DeviceDetail,
  DeviceList,
  LogoutAnswer,
  Me,
  Overview,
  PathDetail,
  PathPage,
  PathQuery,
  TokenScope,
} from './types'

const BASE = '/api/v1/ui'
const ADMIN = '/api/v1/admin'

export class ApiError extends Error {
  readonly status: number

  constructor(message: string, status: number) {
    super(message)
    this.name = 'ApiError'
    this.status = status
  }
}

/** Browser navigation, replaceable in tests. */
export const navigation = {
  assign: (url: string) => window.location.assign(url),
  currentPath: () => window.location.pathname + window.location.search,
}

export const loginUrl = (next: string) => `/auth/login?next=${encodeURIComponent(next)}`

/** Set when the server refuses a page with 403: the session lost the admin role. */
export const access = reactive({ forbidden: false })

/** Sends a request and reads the JSON answer; a failure carries the server's `{"error": ...}` text. */
async function request<T>(url: string, init: RequestInit): Promise<T> {
  let response: Response
  try {
    response = await fetch(url, init)
  } catch (cause) {
    const reason = cause instanceof Error ? cause.message : String(cause)
    throw new ApiError(`The server could not be reached (${reason})`, 0)
  }
  if (!response.ok) {
    throw new ApiError(await errorMessage(response), response.status)
  }
  if (response.status === 204) return undefined as T
  return (await response.json()) as T
}

/** Sends the browser to the login on a 401 and marks the access as forbidden on a 403, then rethrows. */
async function withSession<T>(send: () => Promise<T>): Promise<T> {
  try {
    return await send()
  } catch (cause) {
    if (cause instanceof ApiError && cause.status === 401) {
      navigation.assign(loginUrl(navigation.currentPath()))
    }
    if (cause instanceof ApiError && cause.status === 403) {
      access.forbidden = true
    }
    throw cause
  }
}

/** GET a JSON document of the UI API: a 401 sends the browser to the login, a 403 marks the access as forbidden. */
export const getJson = <T>(url: string): Promise<T> =>
  withSession(() => request<T>(url, { headers: { Accept: 'application/json' } }))

/** POST to the admin API; `body` is sent as JSON when given. A 204 answer resolves to undefined. */
function postJson<T>(url: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = { Accept: 'application/json' }
  const init: RequestInit = { method: 'POST', credentials: 'same-origin', headers }
  if (body !== undefined) {
    headers['Content-Type'] = 'application/json'
    init.body = JSON.stringify(body)
  }
  return withSession(() => request<T>(url, init))
}

async function errorMessage(response: Response): Promise<string> {
  try {
    const body = (await response.json()) as { error?: unknown }
    if (typeof body.error === 'string') return body.error
  } catch {
    // not JSON: fall through to the status line
  }
  return `The server answered ${response.status} ${response.statusText}`.trim()
}

export const fetchOverview = () => getJson<Overview>(`${BASE}/overview`)

export const fetchDevices = () => getJson<DeviceList>(`${BASE}/devices`)

export const fetchDevice = (id: number) => getJson<DeviceDetail>(`${BASE}/devices/${id}`)

export const addDevice = (name: string, write: boolean) =>
  postJson<CreatedDevice>(`${ADMIN}/devices`, { name, write })

export const revokeDevice = (id: number) => postJson<void>(`${ADMIN}/devices/${id}/revoke`)

export const addToken = (deviceId: number, scope: TokenScope, label: string | null) =>
  postJson<CreatedToken>(`${ADMIN}/devices/${deviceId}/tokens`, { scope, label })

export const rotateToken = (id: number) => postJson<CreatedToken>(`${ADMIN}/tokens/${id}/rotate`)

export const revokeToken = (id: number) => postJson<void>(`${ADMIN}/tokens/${id}/revoke`)

export const fetchAdminTokens = () => getJson<AdminTokenList>(`${ADMIN}/admin-tokens`)

export const addAdminToken = (label: string | null) =>
  postJson<CreatedAdminToken>(`${ADMIN}/admin-tokens`, { label })

export const revokeAdminToken = (id: number) => postJson<void>(`${ADMIN}/admin-tokens/${id}/revoke`)

export function fetchPaths(query: PathQuery): Promise<PathPage> {
  const params = new URLSearchParams()
  if (query.q) params.set('q', query.q)
  if (query.origin) params.set('origin', query.origin)
  if (query.after) params.set('after', query.after)
  if (query.limit) params.set('limit', String(query.limit))
  const suffix = params.size > 0 ? `?${params}` : ''
  return getJson<PathPage>(`${BASE}/paths${suffix}`)
}

export const fetchPath = (hash: string) =>
  getJson<PathDetail>(`${BASE}/paths/${encodeURIComponent(hash)}`)

export const fetchMe = () => getJson<Me>(`${BASE}/me`)

/** Starts a session with an admin token, on a server without an identity provider. */
export const loginWithToken = (token: string) =>
  request<void>('/auth/token', {
    method: 'POST',
    credentials: 'same-origin',
    headers: { Accept: 'application/json', 'Content-Type': 'application/json' },
    body: JSON.stringify({ token }),
  })

/** Ends the session; the answer says where to go next. */
export const logout = () =>
  request<LogoutAnswer>('/auth/logout', { method: 'POST', credentials: 'same-origin' })

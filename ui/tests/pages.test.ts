import { flushPromises } from '@vue/test-utils'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { createMemoryHistory } from 'vue-router'
import {
  detail,
  deviceDetail,
  devices,
  firstPage,
  GLIBC,
  HELLO,
  INFO_ONLY,
  overview,
  revokedDeviceDetail,
  secondPage,
  UNKNOWN,
} from './fixtures'
import * as client from '../src/api/client'
import { startApp } from '../src/start'
import { ADMIN, ME_URL, mockApi, openApp, posts, unmountApps } from './helpers'

afterEach(() => {
  unmountApps()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

const failure = (status: number, error: string) => ({ status, body: { error } })

describe('overview', () => {
  it('shows the stores, the hit ratio and the recent pushes', async () => {
    mockApi({ '/api/v1/ui/overview': overview })
    const { wrapper } = await openApp('/')

    const text = wrapper.text()
    expect(text).toContain('3.2 MiB')
    expect(text).toContain('20 GiB')
    expect(text).toContain('50% of 40 GiB budget')
    expect(text).toContain('25% of 13 MiB budget')
    expect(text).toContain('80%')
    expect(text).toContain('since 2026-11-29 12:00 UTC')
    expect(text).toContain('hello-2.12.1')
    expect(text).toContain('workstation')
    expect(text).toContain('speichr 0.2.0')
  })

  const noRequests = { own: 0, upstream_copy: 0, fetched: 0, miss: 0, error: 0 }
  it.each([
    [
      'with requests',
      {},
      ['Authenticated: 35 of 100 (35%)', 'Requests with a read token, from devices whose netrc holds one'],
      ['Give a device a read token in its netrc'],
    ],
    [
      'no requests (n/a)',
      { narinfo: noRequests, authenticated_narinfo: 0 },
      ['Authenticated: n/a', 'Give a device a read token in its netrc to count its reads'],
      ['Requests with a read token, from devices whose netrc holds one'],
    ],
  ])('shows the authenticated share of narinfo requests: %s', async (_row, requests, texts, absent) => {
    mockApi({
      '/api/v1/ui/overview': { ...overview, requests: { ...overview.requests, ...requests } },
    })
    const { wrapper } = await openApp('/')
    for (const text of texts) expect(wrapper.text()).toContain(text)
    for (const text of absent) expect(wrapper.text()).not.toContain(text)
  })

  it.each([
    ['allowed', true, 'Anonymous reads: allowed, a read token is optional'],
    ['refused', false, 'Anonymous reads: refused, every read needs a read token'],
  ])('tells whether anonymous reads are allowed: %s', async (_row, anonymous_reads, shown) => {
    mockApi({ '/api/v1/ui/overview': { ...overview, anonymous_reads } })
    const { wrapper } = await openApp('/')

    expect(wrapper.text()).toContain(shown)
  })

  it.each([
    ['uploads', { paths: 3, nar_bytes: 125_829_120 }, '3 paths, 120 MiB'],
    ['one upload', { paths: 1, nar_bytes: 2048 }, '1 path, 2 KiB'],
    ['nothing uploaded', { paths: 0, nar_bytes: 0 }, 'nothing new'],
    ['recorded before uploads were counted', null, 'not counted'],
  ])('tells what a recent push uploaded: %s', async (_row, uploaded, shown) => {
    const push = { ...overview.recent_pushes[0], uploaded }
    mockApi({ '/api/v1/ui/overview': { ...overview, recent_pushes: [push] } })
    const { wrapper } = await openApp('/')

    const cells = wrapper.findAll('[data-test="recent-pushes"] tbody td')
    expect(cells.map((cell) => cell.text())).toContain(shown)
  })

  it('explains that no push happened yet', async () => {
    mockApi({ '/api/v1/ui/overview': { ...overview, recent_pushes: [] } })
    const { wrapper } = await openApp('/')

    expect(wrapper.text()).toContain('No pushes yet: machines push after a build.')
    expect(wrapper.find('.state-empty svg.logo-mark.outline').exists()).toBe(true)
  })

  it('shows the error of the server and retries', async () => {
    mockApi({ '/api/v1/ui/overview': failure(500, 'database is down') })
    const { wrapper } = await openApp('/')
    expect(wrapper.find('[role=alert]').text()).toContain('database is down')

    mockApi({ '/api/v1/ui/overview': overview })
    await wrapper.find('[role=alert] button').trigger('click')
    await flushPromises()

    expect(wrapper.find('[role=alert]').exists()).toBe(false)
    expect(wrapper.text()).toContain('workstation')
  })
})

describe('devices', () => {
  it('lists active and revoked devices', async () => {
    mockApi({ '/api/v1/ui/devices': devices })
    const { wrapper } = await openApp('/devices')

    const rows = wrapper.findAll('tbody tr')
    expect(rows).toHaveLength(2)
    expect(rows[0]!.text()).toContain('workstation')
    expect(rows[0]!.text()).toContain('active')
    expect(rows[0]!.text()).toContain('1.6 MiB')
    expect(rows[0]!.text()).toContain('3 MiB')
    expect(rows[0]!.findAll('td')).toHaveLength(6)
    expect(rows[1]!.text()).toContain('old-laptop')
    expect(rows[1]!.text()).toContain('revoked')
    expect(wrapper.text()).toContain('since 2026-11-29 12:00 UTC')
  })

  it('lists the columns that fit the page and leaves the rest to the device page', async () => {
    mockApi({ '/api/v1/ui/devices': devices })
    const { wrapper } = await openApp('/devices')

    expect(wrapper.findAll('thead th').map((th) => th.text())).toEqual([
      'Name',
      'State',
      'Last used',
      'Last push',
      'Pushes',
      'Uploaded',
      'Downloaded',
    ])
  })

  it('explains that there is no device', async () => {
    mockApi({ '/api/v1/ui/devices': { ...devices, devices: [] } })
    const { wrapper } = await openApp('/devices')

    expect(wrapper.text()).toContain('No devices yet')
    expect(wrapper.find('.state-empty svg.logo-mark.outline').exists()).toBe(true)
    expect(wrapper.text()).not.toContain('speichr device add')
  })

  it('shows the error of the server', async () => {
    mockApi({ '/api/v1/ui/devices': failure(500, 'broken') })
    const { wrapper } = await openApp('/devices')

    expect(wrapper.find('[role=alert]').text()).toContain('broken')
  })
})

describe('device administration', () => {
  const DEVICES = '/api/v1/ui/devices'
  const DEVICE = '/api/v1/ui/devices/1'
  const secret = (value: string) => ({ id: 20, scope: 'write', label: 'ci', secret: value })
  const created = (body: unknown) => ({ status: 201, body })
  const noContent = { status: 204, body: null }
  const buttonByText = (wrapper: Awaited<ReturnType<typeof openApp>>['wrapper'], text: string) =>
    wrapper.findAll('button').find((b) => b.text() === text)!

  it('links the devices to their pages', async () => {
    mockApi({ [DEVICES]: devices })
    const { wrapper } = await openApp('/devices')

    const links = wrapper.findAll('tbody th a')
    expect(links.map((a) => a.attributes('href'))).toEqual(['/devices/1', '/devices/2'])
  })

  const readToken = { id: 20, scope: 'read', label: null, secret: 'speichr_read' }
  const writeToken = { id: 21, scope: 'write', label: null, secret: 'speichr_write' }

  it('adds a device with a read token only and shows it with its netrc line', async () => {
    let list = devices
    const calls = mockApi({
      [DEVICES]: () => list,
      'POST /api/v1/admin/devices': () => {
        list = { ...devices, devices: [] }
        return created({ device: { id: 3, name: 'new-box' }, tokens: [readToken] })
      },
    })
    const { wrapper } = await openApp('/devices')
    await wrapper.find('#device-name').setValue('new-box')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(posts).toEqual([{ url: '/api/v1/admin/devices', body: { name: 'new-box', write: false } }])
    expect(wrapper.find('[data-test=new-token] strong').text()).toBe('Tokens for new-box')
    expect(wrapper.findAll('[data-test=secret]').map((c) => c.text())).toEqual(['speichr_read'])
    expect(wrapper.find('[data-test=netrc]').text()).toBe(
      'machine localhost login new-box password speichr_read',
    )
    expect(wrapper.text()).toContain('services.speichr-agent.netrcFile')
    expect(wrapper.text()).toContain('not shown again')
    expect(calls.filter((c) => c === DEVICES)).toHaveLength(2)

    await buttonByText(wrapper, 'I have copied the token').trigger('click')
    expect(wrapper.find('[data-test=new-token]').exists()).toBe(false)
  })

  it('adds a device that can push and shows both tokens, each with its own copy button', async () => {
    mockApi({
      [DEVICES]: devices,
      'POST /api/v1/admin/devices': created({
        device: { id: 3, name: 'builder' },
        tokens: [readToken, writeToken],
      }),
    })
    const { wrapper } = await openApp('/devices')
    await wrapper.find('#device-name').setValue('builder')
    await wrapper.find<HTMLInputElement>('#device-write').setValue(true)
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(posts).toEqual([{ url: '/api/v1/admin/devices', body: { name: 'builder', write: true } }])
    expect(wrapper.findAll('[data-test=secret]').map((c) => c.text())).toEqual(['speichr_read', 'speichr_write'])
    expect(wrapper.findAll('[data-test=netrc]')).toHaveLength(1)
    expect(wrapper.text()).toContain('services.speichr-agent.upload.tokenFile')
    expect(wrapper.findAll('[data-test=new-token] button').filter((b) => b.text() === 'Copy')).toHaveLength(3)
    expect(buttonByText(wrapper, 'I have copied the tokens')).toBeDefined()
  })

  it('shows the error of the server when a device cannot be added', async () => {
    mockApi({
      [DEVICES]: devices,
      'POST /api/v1/admin/devices': failure(409, 'a device named x is active'),
    })
    const { wrapper } = await openApp('/devices')
    await wrapper.find('#device-name').setValue('x')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(wrapper.find('[role=alert]').text()).toContain('a device named x is active')
    expect(wrapper.find('[data-test=new-token]').exists()).toBe(false)
  })

  it('lists the tokens of a device', async () => {
    mockApi({ [DEVICE]: deviceDetail })
    const { wrapper } = await openApp('/devices/1')

    const rows = wrapper.findAll('tbody tr')
    expect(rows).toHaveLength(1)
    expect(rows[0]!.text()).toContain('write')
    expect(rows[0]!.text()).toContain('laptop')
    expect(rows[0]!.text()).toContain('active')
    expect(wrapper.find('h2 .count').text()).toBe('1')
  })

  it('hides revoked tokens until they are asked for', async () => {
    mockApi({ [DEVICE]: deviceDetail })
    const { wrapper } = await openApp('/devices/1')
    const toggle = buttonByText(wrapper, 'Show 1 revoked token')

    expect(toggle.attributes('aria-expanded')).toBe('false')
    await toggle.trigger('click')

    expect(wrapper.findAll('tbody tr')).toHaveLength(2)
    expect(wrapper.findAll('tbody tr')[1]!.text()).toContain('revoked')
    expect(wrapper.findAll('tbody tr')[1]!.text()).not.toContain('Rotate')
    expect(buttonByText(wrapper, 'Hide 1 revoked token').attributes('aria-expanded')).toBe('true')
  })

  it('shows what a device pushed, uploaded and downloaded', async () => {
    mockApi({ [DEVICE]: deviceDetail })
    const { wrapper } = await openApp('/devices/1')

    const facts = Object.fromEntries(
      wrapper.findAll('dl.facts div').map((d) => [d.find('dt').text(), d.find('dd').text()]),
    )
    expect(facts['Pushes']).toBe('14')
    expect(facts['Last push']).not.toBe('')
    expect(facts['Uploads stored']).toBe('5')
    expect(facts['Uploads already stored']).toBe('1')
    expect(facts['Uploads refused']).toBe('0')
    expect(facts['Uploads failed']).toBe('0')
    expect(facts['Uploaded']).toBe('1.6 MiB')
    expect(facts['Narinfo requests']).toBe('1,234')
    expect(facts['NARs downloaded']).toBe('56')
    expect(facts['Downloaded']).toBe('3 MiB')
  })

  it('adds a token with scope and label and shows its secret', async () => {
    mockApi({
      [DEVICE]: deviceDetail,
      'POST /api/v1/admin/devices/1/tokens': created(secret('speichr_new')),
    })
    const { wrapper } = await openApp('/devices/1')
    await wrapper.find('#token-scope').setValue('read')
    await wrapper.find('#token-label').setValue('ci')
    await wrapper.findAll('form')[0]!.trigger('submit')
    await flushPromises()

    expect(posts).toEqual([{ url: '/api/v1/admin/devices/1/tokens', body: { scope: 'read', label: 'ci' } }])
    expect(wrapper.find('[data-test=secret]').text()).toBe('speichr_new')
  })

  it('asks before it rotates a token and sends nothing on No', async () => {
    mockApi({
      [DEVICE]: deviceDetail,
      'POST /api/v1/admin/tokens/10/rotate': created(secret('speichr_rotated')),
    })
    const { wrapper } = await openApp('/devices/1')

    await buttonByText(wrapper, 'Rotate').trigger('click')
    expect(wrapper.text()).toContain('Rotate this write token? The old one stops working at once.')
    await buttonByText(wrapper, 'No').trigger('click')
    await flushPromises()

    expect(posts).toEqual([])
    expect(wrapper.find('[data-test=new-token]').exists()).toBe(false)
  })

  it('rotates a token after the confirmation and shows the new secret', async () => {
    mockApi({
      [DEVICE]: deviceDetail,
      'POST /api/v1/admin/tokens/10/rotate': created(secret('speichr_rotated')),
    })
    const { wrapper } = await openApp('/devices/1')
    await buttonByText(wrapper, 'Rotate').trigger('click')
    await buttonByText(wrapper, 'Yes').trigger('click')
    await flushPromises()

    expect(posts).toEqual([{ url: '/api/v1/admin/tokens/10/rotate', body: undefined }])
    expect(wrapper.find('[data-test=secret]').text()).toBe('speichr_rotated')
  })

  it('keeps the new secret on screen when the reload after an action fails', async () => {
    let reloads = 0
    mockApi({
      [DEVICE]: () => (reloads++ === 0 ? deviceDetail : failure(500, 'the database is down')),
      'POST /api/v1/admin/devices/1/tokens': created(secret('speichr_new')),
    })
    const { wrapper } = await openApp('/devices/1')
    await wrapper.findAll('form')[0]!.trigger('submit')
    await flushPromises()

    expect(reloads).toBe(2)
    expect(wrapper.find('[data-test=secret]').text()).toBe('speichr_new')
    expect(wrapper.text()).toContain('the database is down')
  })

  it('shows the error of the server when a token action fails', async () => {
    mockApi({
      [DEVICE]: deviceDetail,
      'POST /api/v1/admin/tokens/10/rotate': failure(409, 'token 10 is revoked'),
    })
    const { wrapper } = await openApp('/devices/1')
    await buttonByText(wrapper, 'Rotate').trigger('click')
    await buttonByText(wrapper, 'Yes').trigger('click')
    await flushPromises()

    expect(wrapper.find('[role=alert]').text()).toContain('token 10 is revoked')
    expect(wrapper.find('[data-test=new-token]').exists()).toBe(false)
  })

  it.each([
    ['the clipboard works', { writeText: vi.fn(async () => undefined) }, 'Copied', false],
    ['there is no clipboard, as over plain http', undefined, 'Copy', true],
  ])('copies the secret when %s', async (_name, clipboard, label, hint) => {
    mockApi({
      [DEVICE]: deviceDetail,
      'POST /api/v1/admin/tokens/10/rotate': created(secret('speichr_rotated')),
    })
    vi.stubGlobal('navigator', { clipboard })
    const { wrapper } = await openApp('/devices/1')
    await buttonByText(wrapper, 'Rotate').trigger('click')
    await buttonByText(wrapper, 'Yes').trigger('click')
    await flushPromises()

    await buttonByText(wrapper, 'Copy').trigger('click')
    await flushPromises()

    expect(wrapper.find('[data-test=new-token] .secret-row button').text()).toBe(label)
    expect(wrapper.text().includes('Copying failed')).toBe(hint)
    if (clipboard) expect(clipboard.writeText).toHaveBeenCalledWith('speichr_rotated')
  })

  it('asks before it revokes a token and sends nothing on No', async () => {
    const calls = mockApi({
      [DEVICE]: deviceDetail,
      'POST /api/v1/admin/tokens/10/revoke': noContent,
    })
    const { wrapper } = await openApp('/devices/1')

    await buttonByText(wrapper, 'Revoke').trigger('click')
    expect(posts).toEqual([])
    await buttonByText(wrapper, 'No').trigger('click')
    expect(posts).toEqual([])
    expect(buttonByText(wrapper, 'Revoke')).toBeDefined()

    await buttonByText(wrapper, 'Revoke').trigger('click')
    await buttonByText(wrapper, 'Yes').trigger('click')
    await flushPromises()

    expect(posts).toEqual([{ url: '/api/v1/admin/tokens/10/revoke', body: undefined }])
    expect(calls.filter((c) => c === DEVICE)).toHaveLength(2)
  })

  it('asks before it revokes a device', async () => {
    mockApi({
      [DEVICE]: deviceDetail,
      'POST /api/v1/admin/devices/1/revoke': noContent,
    })
    const { wrapper } = await openApp('/devices/1')

    await buttonByText(wrapper, 'Revoke device').trigger('click')
    expect(posts).toEqual([])
    await buttonByText(wrapper, 'Yes').trigger('click')
    await flushPromises()

    expect(posts).toEqual([{ url: '/api/v1/admin/devices/1/revoke', body: undefined }])
  })

  it('offers no action for a revoked device', async () => {
    mockApi({ '/api/v1/ui/devices/2': revokedDeviceDetail })
    const { wrapper } = await openApp('/devices/2')

    expect(wrapper.text()).toContain('revoked')
    expect(wrapper.findAll('section button')).toHaveLength(0)
    expect(wrapper.find('section form').exists()).toBe(false)
  })
})

describe('own admin tokens', () => {
  const TOKENS = '/api/v1/admin/admin-tokens'
  const list = {
    tokens: [
      { id: 5, label: 'script', created_at: '2026-11-01T08:00:00Z', last_used_at: '2026-11-30T15:26:20Z', revoked_at: null },
      { id: 6, label: null, created_at: '2026-11-02T08:00:00Z', last_used_at: null, revoked_at: '2026-11-20T08:00:00Z' },
    ],
  }
  const created = { status: 201, body: { id: 7, label: 'ci', secret: 'speichr_admin_new' } }
  const button = (wrapper: Awaited<ReturnType<typeof openApp>>['wrapper'], text: string) =>
    wrapper.findAll('button').find((b) => b.text() === text)!

  it('links the account name in the header to the account page', async () => {
    mockApi({ [TOKENS]: list })
    const { wrapper, router } = await openApp('/')

    expect(wrapper.find('[data-test=account]').attributes('href')).toBe('/account')
    await wrapper.find('[data-test=account]').trigger('click')
    await flushPromises()
    expect(router.currentRoute.value.path).toBe('/account')
  })

  it('shows the user and lists the admin tokens', async () => {
    mockApi({ [TOKENS]: list })
    const { wrapper } = await openApp('/account')

    expect(wrapper.text()).toContain('ada')
    const rows = wrapper.findAll('tbody tr')
    expect(rows).toHaveLength(2)
    expect(rows[0]!.text()).toContain('script')
    expect(rows[0]!.text()).toContain('active')
    expect(rows[1]!.text()).toContain('revoked')
    expect(rows[1]!.text()).not.toContain('Revoke')
  })

  it('creates a token with its label and shows the secret once, also when the reload fails', async () => {
    let reloads = 0
    mockApi({
      [TOKENS]: () => (reloads++ === 0 ? list : failure(500, 'the database is down')),
      [`POST ${TOKENS}`]: created,
    })
    const { wrapper } = await openApp('/account')
    await wrapper.find('#admin-token-label').setValue('ci')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(posts).toEqual([{ url: TOKENS, body: { label: 'ci' } }])
    expect(wrapper.find('[data-test=secret]').text()).toBe('speichr_admin_new')
    expect(wrapper.find('[data-test=new-token]').text()).toContain('SPEICHR_ADMIN__TOKEN')
    expect(wrapper.text()).toContain('the database is down')
  })

  it('asks before it revokes a token and sends nothing on No', async () => {
    const calls = mockApi({
      [TOKENS]: list,
      [`POST ${TOKENS}/5/revoke`]: { status: 204, body: null },
    })
    const { wrapper } = await openApp('/account')

    await button(wrapper, 'Revoke').trigger('click')
    expect(wrapper.text()).toContain('Revoke "script"?')
    await button(wrapper, 'No').trigger('click')
    expect(posts).toEqual([])

    const meCalls = calls.filter((c) => c === ME_URL).length
    await button(wrapper, 'Revoke').trigger('click')
    await button(wrapper, 'Yes').trigger('click')
    await flushPromises()

    expect(posts).toEqual([{ url: `${TOKENS}/5/revoke`, body: undefined }])
    expect(calls.filter((c) => c === TOKENS)).toHaveLength(2)
    expect(calls.filter((c) => c === ME_URL)).toHaveLength(meCalls)
  })

  it('says that a user without a stored account has no admin tokens, instead of an error', async () => {
    const calls = mockApi({ [ME_URL]: { ...ADMIN, has_account: false } })
    const { wrapper } = await openApp('/account')

    expect(wrapper.text()).toContain('This user has no stored account and so no admin tokens.')
    expect(wrapper.find('[role=alert]').exists()).toBe(false)
    expect(wrapper.find('form').exists()).toBe(false)
    expect(calls).not.toContain(TOKENS)
  })

  it('shows the error of the server when an action fails', async () => {
    mockApi({ [TOKENS]: list, [`POST ${TOKENS}`]: failure(400, 'label too long') })
    const { wrapper } = await openApp('/account')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(wrapper.find('[role=alert]').text()).toContain('label too long')
    expect(wrapper.find('[data-test=new-token]').exists()).toBe(false)
  })
})

describe('paths', () => {
  it('searches with the text and origin of the URL and keeps them there', async () => {
    const calls = mockApi({
      '/api/v1/ui/paths?q=hello&origin=own&limit=50': secondPage,
      '/api/v1/ui/paths?q=glibc&origin=own&limit=50': firstPage,
    })
    const { wrapper, router } = await openApp('/paths?q=hello&origin=own')
    expect(calls).toEqual([ME_URL, '/api/v1/ui/paths?q=hello&origin=own&limit=50'])
    expect(wrapper.find<HTMLInputElement>('#path-q').element.value).toBe('hello')
    expect(wrapper.find('tbody').text()).toContain('hello-2.12.1')

    await wrapper.find('#path-q').setValue('glibc')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(router.currentRoute.value.query).toEqual({ q: 'glibc', origin: 'own' })
    expect(wrapper.find('tbody').text()).toContain('glibc-2.40')
    expect(wrapper.find('tbody').text()).not.toContain('hello-2.12.1')
  })

  it('loads the next page when asked and appends it', async () => {
    const calls = mockApi({
      '/api/v1/ui/paths?limit=50': firstPage,
      [`/api/v1/ui/paths?after=${GLIBC}&limit=50`]: secondPage,
    })
    const { wrapper } = await openApp('/paths')
    expect(wrapper.findAll('tbody tr')).toHaveLength(1)

    await wrapper.find('.more button').trigger('click')
    await flushPromises()

    expect(calls).toContain(`/api/v1/ui/paths?after=${GLIBC}&limit=50`)
    expect(wrapper.findAll('tbody tr')).toHaveLength(2)
    expect(wrapper.find('.more').exists()).toBe(false)
  })

  it('explains an empty search', async () => {
    mockApi({ '/api/v1/ui/paths?q=nothing&limit=50': { paths: [], next: null } })
    const { wrapper } = await openApp('/paths?q=nothing')

    expect(wrapper.text()).toContain('No path matches this search')
  })

  it('shows the error of the server, such as a bad parameter', async () => {
    mockApi({ '/api/v1/ui/paths?q=x&limit=50': failure(400, 'q is too long') })
    const { wrapper } = await openApp('/paths?q=x')

    expect(wrapper.find('[role=alert]').text()).toContain('q is too long')
  })
})

describe('path detail', () => {
  it('shows the fields and links references to their page', async () => {
    mockApi({ [`/api/v1/ui/paths/${HELLO}`]: detail })
    const { wrapper } = await openApp(`/paths/${HELLO}`)

    expect(wrapper.find('h1').text()).toBe('hello-2.12.1')
    expect(wrapper.text()).toContain('sha256:abc')
    expect(wrapper.text()).toContain('speichr-1:sig')
    expect(wrapper.text()).toContain('workstation')
    expect(wrapper.find(`a[href="/paths/${GLIBC}"]`).exists()).toBe(true)
    expect(wrapper.text()).toContain('No known path references this one.')
  })

  it('links only the references that are known and says what is missing', async () => {
    mockApi({ [`/api/v1/ui/paths/${HELLO}`]: detail })
    const { wrapper } = await openApp(`/paths/${HELLO}`)

    expect(wrapper.find(`a[href="/paths/${INFO_ONLY}"]`).exists()).toBe(true)
    expect(wrapper.text()).toContain('narinfo only, the NAR is fetched on the first download')
    expect(wrapper.find(`a[href="/paths/${UNKNOWN}"]`).exists()).toBe(false)
    expect(wrapper.text()).toContain('unknown-1.0')
    expect(wrapper.text()).toContain('not known to speichr')
  })

  it('copies the store path and reports the result', async () => {
    mockApi({ [`/api/v1/ui/paths/${HELLO}`]: detail })
    const writeText = vi.fn().mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error('denied'))
    vi.stubGlobal('navigator', { clipboard: { writeText } })
    const { wrapper } = await openApp(`/paths/${HELLO}`)
    const button = wrapper.find('.path-line button')

    await button.trigger('click')
    await flushPromises()
    expect(writeText).toHaveBeenCalledWith(detail.store_path)
    expect(button.text()).toBe('Copied')

    await button.trigger('click')
    await flushPromises()
    expect(button.text()).toBe('Copy failed')
  })

  it('has no copy button where the browser offers no clipboard', async () => {
    mockApi({ [`/api/v1/ui/paths/${HELLO}`]: detail })
    vi.stubGlobal('navigator', {})
    const { wrapper } = await openApp(`/paths/${HELLO}`)

    expect(wrapper.find('.path-line button').exists()).toBe(false)
  })

  it('shows the error of the server for an unknown path', async () => {
    mockApi({ [`/api/v1/ui/paths/${HELLO}`]: failure(404, 'no such store path') })
    const { wrapper } = await openApp(`/paths/${HELLO}`)

    expect(wrapper.find('[role=alert]').text()).toContain('no such store path')
  })
})

describe('unknown route', () => {
  it('shows a not found page', async () => {
    mockApi({})
    const { wrapper } = await openApp('/nowhere/at/all')

    expect(wrapper.text()).toContain('Page not found')
  })
})

describe('start', () => {
  it('mounts on the first route without a navigation of its own', async () => {
    const calls = mockApi({ '/api/v1/ui/overview': overview })
    const target = document.createElement('div')
    document.body.append(target)

    const app = await Promise.race([
      startApp(target, createMemoryHistory('/')),
      new Promise<null>((resolve) => setTimeout(() => resolve(null), 1000)),
    ])
    await flushPromises()

    expect(app).not.toBeNull()
    expect(calls).toEqual([ME_URL, '/api/v1/ui/overview'])
    app?.unmount()
    target.remove()
  })
})

describe('login', () => {
  const stubNavigation = (path = '/') => {
    vi.spyOn(client.navigation, 'currentPath').mockReturnValue(path)
    return vi.spyOn(client.navigation, 'assign').mockImplementation(() => {})
  }

  it('shows the pages and the name of an admin in the header', async () => {
    mockApi({ '/api/v1/ui/devices': devices })
    const { wrapper } = await openApp('/devices')

    expect(wrapper.find('[data-test=account]').text()).toBe('Ada L')
    expect(wrapper.text()).toContain('workstation')
  })

  it('sends a browser without a session to the login and back to the page', async () => {
    const assign = stubNavigation('/paths?q=hello world')
    mockApi({ [ME_URL]: failure(401, 'not logged in') })
    await openApp('/paths')

    expect(assign).toHaveBeenCalledWith('/auth/login?next=%2Fpaths%3Fq%3Dhello%20world')
  })

  it('sends an expired session to the login from a page request', async () => {
    const assign = stubNavigation('/devices')
    mockApi({ '/api/v1/ui/devices': failure(401, 'session expired') })
    await openApp('/devices')

    expect(assign).toHaveBeenCalledWith('/auth/login?next=%2Fdevices')
  })

  it('tells a user without the admin role and fetches no page', async () => {
    const calls = mockApi({
      [ME_URL]: { name: 'anna', display_name: null, admin: false, has_account: true, by_token: false },
    })
    const { wrapper } = await openApp('/devices')

    expect(wrapper.text()).toContain('You are logged in as anna, but you are not an admin')
    expect(wrapper.text()).toContain('speichr user grant anna')
    expect(wrapper.find('nav').exists()).toBe(false)
    expect(calls).toEqual([ME_URL])
  })

  it.each([
    { name: 'follows the redirect of the provider', redirect: 'https://idp.example/logout', target: 'https://idp.example/logout' },
    { name: 'goes to the logged-out page without one', redirect: null, target: '/logged-out' },
  ])('logs out and $name', async ({ redirect, target }) => {
    const assign = stubNavigation()
    const calls = mockApi({ '/api/v1/ui/overview': overview, '/auth/logout': { redirect } })
    const { wrapper } = await openApp('/')
    const fetchMock = vi.mocked(fetch)

    await wrapper.find('.account button').trigger('click')
    await flushPromises()

    expect(calls).toContain('/auth/logout')
    expect(fetchMock).toHaveBeenCalledWith('/auth/logout', {
      method: 'POST',
      credentials: 'same-origin',
    })
    expect(assign).toHaveBeenCalledWith(target)
  })

  it('shows the no-access view when a page is refused for a lost admin role', async () => {
    mockApi({ '/api/v1/ui/devices': failure(403, 'not an admin') })
    const { wrapper } = await openApp('/devices')

    expect(wrapper.text()).toContain('You are logged in as Ada L, but you are not an admin')
    expect(wrapper.find('nav').exists()).toBe(false)
  })

  it('asks for the session when a link leaves the logged-out page', async () => {
    const calls = mockApi({ '/api/v1/ui/overview': overview })
    const { wrapper, router } = await openApp('/logged-out')

    await router.push('/')
    await flushPromises()

    expect(calls).toEqual([ME_URL, '/api/v1/ui/overview'])
    expect(wrapper.find('[data-test=account]').text()).toBe('Ada L')
  })

  describe('with an admin token', () => {
    const TOKEN = 'speichr_admin_abc'
    async function logInWith(url: string, reply: unknown) {
      const calls = mockApi({ '/auth/token': reply, '/api/v1/ui/devices': devices, '/api/v1/ui/overview': overview })
      const { wrapper, router } = await openApp(url)
      expect(calls).toEqual([])
      await wrapper.find('input[type=password]').setValue(` ${TOKEN} `)
      await wrapper.find('form').trigger('submit')
      await flushPromises()
      return { wrapper, router }
    }

    it.each([
      { name: 'the page the login started from', url: '/login?next=%2Fdevices', page: '/devices' },
      { name: 'the start page without one', url: '/login', page: '/' },
      { name: 'the start page instead of another site', url: '/login?next=https%3A%2F%2Fevil.example', page: '/' },
      { name: 'the start page instead of another host', url: '/login?next=%2F%2Fevil.example', page: '/' },
    ])('logs in and goes to $name', async ({ url, page }) => {
      const { wrapper, router } = await logInWith(url, { status: 204, body: null })

      expect(posts).toEqual([{ url: '/auth/token', body: { token: TOKEN } }])
      expect(router.currentRoute.value.fullPath).toBe(page)
      expect(wrapper.find('[data-test=account]').exists()).toBe(true)
    })

    it('stays on the form with the reason when the token is refused', async () => {
      const assign = stubNavigation()
      const { wrapper, router } = await logInWith('/login', failure(401, 'not a valid admin token'))

      expect(wrapper.find('[role=alert]').text()).toBe('not a valid admin token')
      expect(router.currentRoute.value.path).toBe('/login')
      expect(assign).not.toHaveBeenCalled()
    })

    it('offers no new admin tokens to a session made with one', async () => {
      mockApi({ [ME_URL]: { ...ADMIN, by_token: true }, '/api/v1/admin/admin-tokens': { tokens: [] } })
      const { wrapper } = await openApp('/account')

      expect(wrapper.find('form').exists()).toBe(false)
      expect(wrapper.text()).toContain('speichr user token create')
    })
  })

  it('shows the logged-out page without asking for the session', async () => {
    const calls = mockApi({})
    const { wrapper } = await openApp('/logged-out')

    expect(wrapper.text()).toContain('You are logged out.')
    expect(wrapper.find('a[href="/auth/login?next=%2F"]').exists()).toBe(true)
    expect(calls).toEqual([])
  })
})

describe('theme', () => {
  it('shows the logo mark and the name in the header', async () => {
    mockApi({ '/api/v1/ui/overview': overview })
    const { wrapper } = await openApp('/')

    const brand = wrapper.find('.site-header .brand')
    expect(brand.find('svg.logo-mark').exists()).toBe(true)
    expect(brand.find('svg.logo-mark').attributes('aria-hidden')).toBe('true')
    expect(brand.text()).toBe('speichr')
  })

  it('shows the animated mark while a page loads and keeps the status role', async () => {
    mockApi({})
    const answered = globalThis.fetch
    vi.stubGlobal('fetch', (url: string, init?: RequestInit) =>
      url === '/api/v1/ui/overview' ? new Promise<Response>(() => {}) : answered(url, init),
    )
    const { wrapper } = await openApp('/')

    expect(wrapper.find('[role=status] svg.logo-mark.loading').exists()).toBe(true)
    expect(wrapper.find('[role=status]').text()).toContain('Loading')
  })
})

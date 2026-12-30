import { flushPromises, mount } from '@vue/test-utils'
import { vi } from 'vitest'
import { createMemoryHistory } from 'vue-router'
import App from '../src/App.vue'
import { createAppRouter } from '../src/router'

export const ME_URL = '/api/v1/ui/me'
export const ADMIN = { name: 'ada', display_name: 'Ada L', admin: true, has_account: true, by_token: false }

type Reply = unknown | { status: number; body: unknown }

/** Bodies of the POST requests of the current test, in order. */
export const posts: { url: string; body: unknown }[] = []

/**
 * Mocks `fetch`, with an admin session unless `/me` is given: the key is the path with query (`POST <path>` for a POST),
 * the value the JSON body (or a failure). A reply may be a function, to answer differently each time.
 */
export function mockApi(replies: Record<string, Reply | (() => Reply)>) {
  const calls: string[] = []
  posts.length = 0
  const all: Record<string, Reply | (() => Reply)> = { [ME_URL]: ADMIN, ...replies }
  const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
    calls.push(url)
    const post = init?.method === 'POST'
    if (post) posts.push({ url, body: typeof init?.body === 'string' ? JSON.parse(init.body) : undefined })
    const key = post && `POST ${url}` in all ? `POST ${url}` : url
    if (!(key in all)) {
      return new Response(JSON.stringify({ error: `unmocked ${key}` }), { status: 500 })
    }
    const entry = all[key]
    const reply = typeof entry === 'function' ? (entry as () => Reply)() : entry
    if (reply && typeof reply === 'object' && 'status' in reply && 'body' in reply) {
      const failure = reply as { status: number; body: unknown }
      if (failure.status === 204) return new Response(null, { status: 204 })
      return new Response(JSON.stringify(failure.body), { status: failure.status })
    }
    return new Response(JSON.stringify(reply), { status: 200 })
  })
  vi.stubGlobal('fetch', fetchMock)
  return calls
}

const mounted: { unmount: () => void }[] = []

/** Unmounts every app of the test, so none reacts to the next test's state. */
export function unmountApps() {
  for (const wrapper of mounted.splice(0)) wrapper.unmount()
}

/** Mounts the whole app at `url` and waits for the first requests to settle. */
export async function openApp(url: string) {
  const router = createAppRouter(createMemoryHistory('/'))
  await router.push(url)
  await router.isReady()
  const wrapper = mount(App, { global: { plugins: [router] } })
  mounted.push(wrapper)
  await flushPromises()
  return { wrapper, router }
}

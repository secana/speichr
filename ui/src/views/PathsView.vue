<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { fetchPaths } from '../api/client'
import type { Origin, PathSummary } from '../api/types'
import StateView from '../components/StateView.vue'
import StorePathLink from '../components/StorePathLink.vue'
import TimeAgo from '../components/TimeAgo.vue'
import { formatBytes } from '../format'

const PAGE_SIZE = 50

const route = useRoute()
const router = useRouter()

function single(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

const q = computed(() => single(route.query.q))
const origin = computed<Origin | ''>(() => {
  const value = single(route.query.origin)
  return value === 'own' || value === 'upstream' ? value : ''
})

const queryInput = ref(q.value)
const rows = ref<PathSummary[]>([])
const next = ref<string | null>(null)
const loading = ref(true)
const loadingMore = ref(false)
const error = ref<string | null>(null)
let generation = 0

async function load(after?: string) {
  const mine = ++generation
  if (after) loadingMore.value = true
  else loading.value = true
  error.value = null
  try {
    const page = await fetchPaths({ q: q.value, origin: origin.value || undefined, after, limit: PAGE_SIZE })
    if (mine !== generation) return
    rows.value = after ? [...rows.value, ...page.paths] : page.paths
    next.value = page.next
  } catch (cause) {
    if (mine !== generation) return
    error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    if (mine === generation) {
      loading.value = false
      loadingMore.value = false
    }
  }
}

watch(
  () => [q.value, origin.value],
  () => {
    queryInput.value = q.value
    rows.value = []
    next.value = null
    void load()
  },
  { immediate: true },
)

function updateQuery(changes: { q?: string; origin?: Origin | '' }) {
  const query: Record<string, string> = {}
  const nextQ = changes.q ?? q.value
  const nextOrigin = changes.origin ?? origin.value
  if (nextQ) query.q = nextQ
  if (nextOrigin) query.origin = nextOrigin
  void router.push({ path: '/paths', query })
}

const submit = () => updateQuery({ q: queryInput.value.trim() })
const selectOrigin = (event: Event) =>
  updateQuery({ origin: (event.target as HTMLSelectElement).value as Origin | '' })

const empty = computed(() => {
  if (loading.value || error.value || rows.value.length > 0) return null
  return q.value || origin.value
    ? 'No path matches this search. Try a part of the name or the first characters of the hash.'
    : 'No paths are stored yet: they appear after the first pull-through or push.'
})
</script>

<template>
  <section>
    <h1>Paths</h1>
    <form class="search" role="search" @submit.prevent="submit">
      <label for="path-q">Search by name or hash</label>
      <input id="path-q" v-model="queryInput" type="search" maxlength="200" placeholder="hello, openssl, 3f2a9c..." autocomplete="off" />
      <label for="path-origin">Origin</label>
      <select id="path-origin" :value="origin" @change="selectOrigin">
        <option value="">All origins</option>
        <option value="own">Own</option>
        <option value="upstream">Upstream</option>
      </select>
      <button type="submit">Search</button>
    </form>

    <StateView :loading="loading" :error="error" :empty="empty" @retry="load()">
      <div class="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">Path</th>
              <th scope="col">Origin</th>
              <th scope="col" class="num">NAR size</th>
              <th scope="col">Added</th>
              <th scope="col">Last access</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="path in rows" :key="path.store_path">
              <td><StorePathLink :store-path="path.store_path" /></td>
              <td><span :class="['badge', `badge-${path.origin}`]">{{ path.origin }}</span></td>
              <td class="num">{{ formatBytes(path.nar_size) }}</td>
              <td>
                <TimeAgo :iso="path.created_at" />
                <span v-if="!path.stored" class="muted" title="Only the narinfo is kept; the NAR is fetched on demand"> (narinfo only)</span>
              </td>
              <td><TimeAgo :iso="path.last_access_at" /></td>
            </tr>
          </tbody>
        </table>
      </div>
      <p v-if="next" class="more">
        <button type="button" :disabled="loadingMore" @click="load(next ?? undefined)">
          {{ loadingMore ? 'Loading' : 'Load more' }}
        </button>
      </p>
    </StateView>
  </section>
</template>

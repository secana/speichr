<script setup lang="ts">
import { computed } from 'vue'
import { fetchOverview } from '../api/client'
import type { PushUploads } from '../api/types'
import MeterBar from '../components/MeterBar.vue'
import RatioRing from '../components/RatioRing.vue'
import StateView from '../components/StateView.vue'
import StorePathLink from '../components/StorePathLink.vue'
import TimeAgo from '../components/TimeAgo.vue'
import { useResource } from '../composables'
import { formatAbsolute, formatBytes, formatPercent, formatUptime, percent, pluralize } from '../format'

const { data, error, loading, reload } = useResource(fetchOverview)

const narinfo = computed(() => data.value?.requests.narinfo)
const narinfoTotal = computed(() => {
  const n = narinfo.value
  return n ? n.own + n.upstream_copy + n.fetched + n.miss + n.error : 0
})
/** Narinfo requests answered from what was stored. */
const hitRatio = computed(() => {
  const n = narinfo.value
  return n && narinfoTotal.value > 0 ? (n.own + n.upstream_copy) / narinfoTotal.value : null
})
const authenticated = computed(() => {
  const count = data.value?.requests.authenticated_narinfo ?? 0
  const total = narinfoTotal.value
  if (total === 0) return 'n/a'
  return `${count.toLocaleString('en')} of ${total.toLocaleString('en')} (${formatPercent(percent(count, total))})`
})
/** What a push brought: its device's uploads that no earlier push of it claimed. */
function uploadedText(uploaded: PushUploads | null): string {
  if (uploaded === null) return 'not counted'
  if (uploaded.paths === 0) return 'nothing new'
  return `${pluralize(uploaded.paths, 'path')}, ${formatBytes(uploaded.nar_bytes)}`
}

const budget = computed(() => data.value?.store.upstream_budget_bytes ?? 0)
const budgetUsed = computed(() => percent(data.value?.store.upstream.bytes ?? 0, budget.value))
const ownBudget = computed(() => data.value?.store.own_budget_bytes ?? 0)
const ownBudgetUsed = computed(() => percent(data.value?.store.own.bytes ?? 0, ownBudget.value))
</script>

<template>
  <section>
    <h1>Overview</h1>
    <StateView :loading="loading" :error="error" @retry="reload">
      <template v-if="data">
        <div class="grid">
          <article class="card">
            <h2>Own builds</h2>
            <p class="big">{{ formatBytes(data.store.own.bytes) }}</p>
            <p class="muted">{{ pluralize(data.store.own.paths, 'path') }} pushed by your machines</p>
            <MeterBar
              :segments="[{ label: 'used', value: data.store.own.bytes, tone: 'own' }]"
              :total="ownBudget"
              :label="`Own builds use ${formatPercent(ownBudgetUsed)} of the budget`"
            />
            <p class="meter-caption">
              <span>{{ formatPercent(ownBudgetUsed) }} of {{ formatBytes(ownBudget) }} budget</span>
            </p>
          </article>

          <article class="card">
            <h2>Upstream copies</h2>
            <p class="big">{{ formatBytes(data.store.upstream.bytes) }}</p>
            <p class="muted">{{ pluralize(data.store.upstream.paths, 'path') }} from the upstream caches</p>
            <MeterBar
              :segments="[{ label: 'used', value: data.store.upstream.bytes, tone: 'upstream' }]"
              :total="budget"
              :label="`Upstream copies use ${formatPercent(budgetUsed)} of the budget`"
            />
            <p class="meter-caption">
              <span>{{ formatPercent(budgetUsed) }} of {{ formatBytes(budget) }} budget</span>
              <span v-if="data.last_budget_check" class="muted">budget checked <TimeAgo :iso="data.last_budget_check" /></span>
              <span v-else class="muted">budget not checked yet</span>
            </p>
          </article>

          <article class="card card-end">
            <h2>Served</h2>
            <p class="big">{{ formatBytes(data.requests.nar_served_bytes.own + data.requests.nar_served_bytes.upstream) }}</p>
            <p class="muted">
              {{ formatBytes(data.requests.nar_served_bytes.own) }} own,
              {{ formatBytes(data.requests.nar_served_bytes.upstream) }} upstream
            </p>
            <p class="muted">
              {{ pluralize(data.requests.nar.stored, 'NAR') }} from storage,
              {{ data.requests.nar.fetched.toLocaleString('en') }} fetched,
              {{ data.requests.nar.not_found.toLocaleString('en') }} not found,
              {{ pluralize(data.requests.nar.error, 'error') }}
            </p>
            <p class="muted">since {{ formatAbsolute(data.counted_since) }}</p>
          </article>

          <article class="card card-wide">
            <h2>Hit ratio</h2>
            <div class="ring-row">
              <RatioRing :ratio="hitRatio" />
              <dl class="counts" v-if="narinfo">
                <div><dt>Own</dt><dd>{{ narinfo.own.toLocaleString('en') }}</dd></div>
                <div><dt>Stored copy</dt><dd>{{ narinfo.upstream_copy.toLocaleString('en') }}</dd></div>
                <div><dt>Fetched now</dt><dd>{{ narinfo.fetched.toLocaleString('en') }}</dd></div>
                <div><dt>Not found</dt><dd>{{ narinfo.miss.toLocaleString('en') }}</dd></div>
                <div><dt>Errors</dt><dd>{{ narinfo.error.toLocaleString('en') }}</dd></div>
              </dl>
            </div>
            <p class="muted">Narinfo requests answered from storage, since {{ formatAbsolute(data.counted_since) }}.</p>
            <p>Authenticated: {{ authenticated }}</p>
            <p v-if="data.requests.authenticated_narinfo === 0" class="muted">Give a device a read token in its netrc to count its reads.</p>
            <p v-else class="muted">Requests with a read token, from devices whose netrc holds one.</p>
            <p data-test="anonymous-reads">
              Anonymous reads:
              <template v-if="data.anonymous_reads">allowed, a read token is optional</template>
              <template v-else>refused, every read needs a read token</template>
            </p>
          </article>
        </div>

        <h2>Recent pushes</h2>
        <p class="muted">A device pushes the outputs of each build. Uploaded is what it sent for the push: nothing new when the cache already had every path.</p>
        <StateView :loading="false" :error="null" :empty="data.recent_pushes.length === 0 ? 'No pushes yet: machines push after a build.' : null">
          <div class="table-wrap">
            <table data-test="recent-pushes">
              <thead>
                <tr><th scope="col">Path</th><th scope="col">Device</th><th scope="col">Uploaded</th><th scope="col">Pushed</th></tr>
              </thead>
              <tbody>
                <tr v-for="push in data.recent_pushes" :key="push.store_path + push.pushed_at">
                  <td><StorePathLink :store-path="push.store_path" /></td>
                  <td>{{ push.device }}</td>
                  <td :class="{ muted: !push.uploaded?.paths }">{{ uploadedText(push.uploaded) }}</td>
                  <td><TimeAgo :iso="push.pushed_at" /></td>
                </tr>
              </tbody>
            </table>
          </div>
        </StateView>

        <footer class="page-footer muted">
          <span>speichr {{ data.version }}</span>
          <span>up {{ formatUptime(data.started_at) }}</span>
          <span v-if="data.last_gc">last GC <TimeAgo :iso="data.last_gc" /></span>
          <span v-else>no GC run yet</span>
        </footer>
      </template>
    </StateView>
  </section>
</template>

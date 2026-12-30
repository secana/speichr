<script setup lang="ts">
import { computed, ref } from 'vue'
import { fetchPath } from '../api/client'
import StateView from '../components/StateView.vue'
import StorePathLink from '../components/StorePathLink.vue'
import TimeAgo from '../components/TimeAgo.vue'
import { useResource } from '../composables'
import { formatBytes, splitStorePath } from '../format'

const props = defineProps<{ hash: string }>()

const { data, error, loading, reload } = useResource(() => fetchPath(props.hash))
const name = computed(() => (data.value ? splitStorePath(data.value.store_path).name : ''))

/** `navigator.clipboard` is missing on plain HTTP, which is how a LAN server is often reached. */
const canCopy = typeof navigator !== 'undefined' && navigator.clipboard !== undefined
const copyLabel = ref('Copy')

async function copy(text: string) {
  try {
    await navigator.clipboard.writeText(text)
    copyLabel.value = 'Copied'
  } catch {
    copyLabel.value = 'Copy failed'
  }
}
</script>

<template>
  <section>
    <p class="crumb"><RouterLink to="/paths">Paths</RouterLink></p>
    <StateView :loading="loading" :error="error" @retry="reload">
      <template v-if="data">
        <h1>{{ name || props.hash }}</h1>
        <p class="path-line">
          <code>{{ data.store_path }}</code>
          <button v-if="canCopy" type="button" class="link-button" @click="copy(data.store_path)">{{ copyLabel }}</button>
        </p>

        <dl class="facts">
          <div><dt>Origin</dt><dd><span :class="['badge', `badge-${data.origin}`]">{{ data.origin }}</span></dd></div>
          <div>
            <dt>NAR stored</dt>
            <dd>{{ data.stored ? 'yes' : 'no, only the narinfo (fetched on demand)' }}</dd>
          </div>
          <div><dt>NAR size</dt><dd>{{ formatBytes(data.nar_size) }}</dd></div>
          <div v-if="data.file_size !== null"><dt>File size</dt><dd>{{ formatBytes(data.file_size) }}<span v-if="data.compression" class="muted"> ({{ data.compression }})</span></dd></div>
          <div><dt>NAR hash</dt><dd><code>{{ data.nar_hash }}</code></dd></div>
          <div v-if="data.file_hash"><dt>File hash</dt><dd><code>{{ data.file_hash }}</code></dd></div>
          <div v-if="data.deriver"><dt>Deriver</dt><dd><code>{{ data.deriver }}</code></dd></div>
          <div v-if="data.ca"><dt>Content address</dt><dd><code>{{ data.ca }}</code></dd></div>
          <div><dt>Created</dt><dd><TimeAgo :iso="data.created_at" /></dd></div>
          <div><dt>Last access</dt><dd><TimeAgo :iso="data.last_access_at" /></dd></div>
          <div>
            <dt>Signatures</dt>
            <dd>
              <ul v-if="data.signatures.length > 0" class="plain">
                <li v-for="signature in data.signatures" :key="signature"><code class="wrap-anywhere">{{ signature }}</code></li>
              </ul>
              <span v-else class="muted">none</span>
            </dd>
          </div>
        </dl>

        <h2>Pushes</h2>
        <p v-if="data.pushes.length === 0" class="muted">Not pushed as a root by any device.</p>
        <ul v-else class="plain">
          <li v-for="push in data.pushes" :key="push.device + push.pushed_at">
            {{ push.device }}, <TimeAgo :iso="push.pushed_at" />
          </li>
        </ul>

        <h2>References <span class="count">{{ data.references.length }}</span></h2>
        <p v-if="data.references.length === 0" class="muted">This path references no other path.</p>
        <ul v-else class="plain">
          <li v-for="reference in data.references" :key="reference.store_path">
            <StorePathLink v-if="reference.known" :store-path="reference.store_path" />
            <span v-else class="muted">{{ splitStorePath(reference.store_path).name }}</span>
            <span v-if="!reference.known" class="muted"> (not known to speichr)</span>
            <span v-else-if="!reference.stored" class="muted"> (narinfo only, the NAR is fetched on the first download)</span>
          </li>
        </ul>

        <h2>Referenced by <span class="count">{{ data.referrers.length }}</span></h2>
        <p v-if="data.referrers.length === 0" class="muted">No known path references this one.</p>
        <ul v-else class="plain">
          <li v-for="referrer in data.referrers" :key="referrer.store_path">
            <StorePathLink :store-path="referrer.store_path" />
          </li>
        </ul>
      </template>
    </StateView>
  </section>
</template>

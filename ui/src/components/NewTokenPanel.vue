<script setup lang="ts">
import { computed, reactive, ref } from 'vue'
import type { TokenScope } from '../api/types'

interface PanelToken {
  id?: number
  /** Without `scope` the token is an admin token and the usage hint comes from the slot. */
  scope?: TokenScope
  label: string | null
  secret: string
}

/** With `device` the heading names the device and a read token gets a netrc line. */
const props = defineProps<{ tokens: PanelToken[]; device?: string }>()
defineEmits<{ done: [] }>()

const host = window.location.hostname
const copyLabels = reactive<Record<string, string>>({})
const copyHint = ref<string | null>(null)

const plural = computed(() => props.tokens.length > 1)
const heading = computed(() => {
  if (props.device) return `Tokens for ${props.device}`
  const token = props.tokens[0]
  return `New ${token?.scope ?? 'admin'} token${token?.label ? ` "${token.label}"` : ''}`
})
const doneLabel = computed(() => (plural.value ? 'I have copied the tokens' : 'I have copied the token'))

const scopeLabel = (token: PanelToken) =>
  token.scope ? `${token.scope === 'read' ? 'Read' : 'Write'} token` : 'Admin token'

const netrcLine = (token: PanelToken) =>
  `machine ${host} login ${props.device} password ${token.secret}`

async function copy(key: string, text: string) {
  try {
    await navigator.clipboard.writeText(text)
    copyLabels[key] = 'Copied'
    copyHint.value = null
  } catch {
    copyLabels[key] = 'Copy'
    copyHint.value = 'Copying failed: select the text above and copy it by hand.'
  }
}
</script>

<template>
  <div class="new-token" role="status" data-test="new-token">
    <p><strong>{{ heading }}</strong></p>
    <p>{{ plural ? 'These tokens are' : 'This token is' }} not shown again.</p>
    <section v-for="(token, index) in tokens" :key="token.id ?? index" class="new-token-item">
      <h3 v-if="device || plural" class="new-token-scope">
        {{ scopeLabel(token) }}<template v-if="token.label"> "{{ token.label }}"</template>
      </h3>
      <div class="secret-row">
        <code class="secret" data-test="secret">{{ token.secret }}</code>
        <button type="button" @click="copy(`secret-${index}`, token.secret)">{{ copyLabels[`secret-${index}`] ?? 'Copy' }}</button>
      </div>
      <template v-if="!token.scope">
        <p class="muted"><slot /></p>
      </template>
      <template v-else-if="token.scope === 'write'">
        <p class="muted">
          Put it into the file of <code>services.speichr-agent.upload.tokenFile</code> on the machine.
        </p>
      </template>
      <template v-else>
        <div v-if="device" class="secret-row">
          <code class="secret" data-test="netrc">{{ netrcLine(token) }}</code>
          <button type="button" @click="copy(`netrc-${index}`, netrcLine(token))">{{ copyLabels[`netrc-${index}`] ?? 'Copy' }}</button>
        </div>
        <p class="muted">
          For reading the cache: put the line into the netrc file of
          <code>services.speichr-agent.netrcFile</code> on the machine.
        </p>
      </template>
    </section>
    <p v-if="copyHint" class="muted">{{ copyHint }}</p>
    <p class="actions">
      <button type="button" @click="$emit('done')">{{ doneLabel }}</button>
    </p>
  </div>
</template>

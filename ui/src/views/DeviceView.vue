<script setup lang="ts">
import { computed, ref } from 'vue'
import { addToken, fetchDevice, revokeDevice, revokeToken, rotateToken } from '../api/client'
import type { CreatedToken, TokenScope } from '../api/types'
import NewTokenPanel from '../components/NewTokenPanel.vue'
import StateView from '../components/StateView.vue'
import TimeAgo from '../components/TimeAgo.vue'
import { useResource } from '../composables'
import { formatBytes, pluralize } from '../format'

const props = defineProps<{ id: number }>()

const { data, error, loading, reload } = useResource(() => fetchDevice(props.id))

const scope = ref<TokenScope>('write')
const label = ref('')
const created = ref<{ device: string; token: CreatedToken } | null>(null)
const showRevoked = ref(false)
const actionError = ref<string | null>(null)
const busy = ref(false)
/** What waits for a Yes or No: `device` or `token-<id>`. */
const confirming = ref<string | null>(null)

async function run(action: () => Promise<void>) {
  busy.value = true
  actionError.value = null
  try {
    await action()
    confirming.value = null
    await reload()
  } catch (cause) {
    actionError.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    busy.value = false
  }
}

const deviceName = () => data.value?.name ?? ''

const activeTokens = computed(() => data.value?.tokens.filter((t) => !t.revoked_at) ?? [])
const revokedCount = computed(() => (data.value?.tokens.length ?? 0) - activeTokens.value.length)
/** A revoked device has only revoked tokens: they are its whole list, so no toggle hides them. */
const toggleRevoked = computed(() => revokedCount.value > 0 && !data.value?.revoked_at)
const visibleTokens = computed(() =>
  showRevoked.value || data.value?.revoked_at ? (data.value?.tokens ?? []) : activeTokens.value,
)
const revokedToggleLabel = computed(
  () => `${showRevoked.value ? 'Hide' : 'Show'} ${pluralize(revokedCount.value, 'revoked token')}`,
)

const add = () =>
  run(async () => {
    created.value = {
      device: deviceName(),
      token: await addToken(props.id, scope.value, label.value.trim() || null),
    }
    label.value = ''
  })

const rotate = (tokenId: number) =>
  run(async () => {
    created.value = { device: deviceName(), token: await rotateToken(tokenId) }
  })

const revokeOneToken = (tokenId: number) => run(() => revokeToken(tokenId))

const revokeThisDevice = () => run(() => revokeDevice(props.id))
</script>

<template>
  <section>
    <p class="crumb"><RouterLink to="/devices">Devices</RouterLink></p>
    <NewTokenPanel v-if="created" :key="created.token.id" :tokens="[created.token]" :device="created.device" @done="created = null" />
    <p v-if="actionError" class="form-error" role="alert">{{ actionError }}</p>
    <StateView :loading="loading" :error="error" @retry="reload">
      <template v-if="data">
        <h1>{{ data.name }}</h1>
        <dl class="facts">
          <div>
            <dt>State</dt>
            <dd>
              <span v-if="data.revoked_at" class="badge badge-revoked" :title="`Revoked ${data.revoked_at}`">revoked</span>
              <span v-else class="badge badge-active">active</span>
            </dd>
          </div>
          <div><dt>Created</dt><dd><TimeAgo :iso="data.created_at" /></dd></div>
          <div><dt>Last used</dt><dd><TimeAgo :iso="data.last_used_at" /></dd></div>
        </dl>

        <h2>Activity</h2>
        <dl class="facts">
          <div><dt>Pushes</dt><dd>{{ data.pushes.toLocaleString('en') }}</dd></div>
          <div><dt>Last push</dt><dd><TimeAgo :iso="data.last_push_at" /></dd></div>
          <div><dt>Uploads stored</dt><dd>{{ data.activity.uploads.stored.toLocaleString('en') }}</dd></div>
          <div><dt>Uploads already stored</dt><dd>{{ data.activity.uploads.already_stored.toLocaleString('en') }}</dd></div>
          <div><dt>Uploads refused</dt><dd>{{ data.activity.uploads.refused.toLocaleString('en') }}</dd></div>
          <div><dt>Uploads failed</dt><dd>{{ data.activity.uploads.failed.toLocaleString('en') }}</dd></div>
          <div><dt>Uploaded</dt><dd>{{ formatBytes(data.activity.upload_nar_bytes) }}</dd></div>
          <div><dt>Narinfo requests</dt><dd>{{ data.activity.downloads.narinfo.toLocaleString('en') }}</dd></div>
          <div><dt>NARs downloaded</dt><dd>{{ data.activity.downloads.nar.toLocaleString('en') }}</dd></div>
          <div><dt>Downloaded</dt><dd>{{ formatBytes(data.activity.downloads.nar_bytes) }}</dd></div>
        </dl>

        <h2>Tokens <span class="count">{{ visibleTokens.length }}</span></h2>
        <p v-if="data.tokens.length === 0" class="muted">This device has no token.</p>
        <p v-else-if="visibleTokens.length === 0" class="muted">This device has no active token.</p>
        <div v-else class="table-wrap">
          <table>
            <thead>
              <tr>
                <th scope="col">Scope</th>
                <th scope="col">Label</th>
                <th scope="col">Created</th>
                <th scope="col">Last used</th>
                <th scope="col">State</th>
                <th v-if="!data.revoked_at" scope="col">Actions</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="token in visibleTokens" :key="token.id">
                <th scope="row">{{ token.scope }}</th>
                <td>{{ token.label ?? '' }}</td>
                <td><TimeAgo :iso="token.created_at" /></td>
                <td><TimeAgo :iso="token.last_used_at" /></td>
                <td>
                  <span v-if="token.revoked_at" class="badge badge-revoked" :title="`Revoked ${token.revoked_at}`">revoked</span>
                  <span v-else class="badge badge-active">active</span>
                </td>
                <td v-if="!data.revoked_at">
                  <div v-if="!token.revoked_at" class="actions">
                    <template v-if="confirming === `revoke-${token.id}`">
                      <span>Revoke this {{ token.scope }} token?</span>
                      <button type="button" class="danger" :disabled="busy" @click="revokeOneToken(token.id)">Yes</button>
                      <button type="button" :disabled="busy" @click="confirming = null">No</button>
                    </template>
                    <template v-else-if="confirming === `rotate-${token.id}`">
                      <span>Rotate this {{ token.scope }} token? The old one stops working at once.</span>
                      <button type="button" class="danger" :disabled="busy" @click="rotate(token.id)">Yes</button>
                      <button type="button" :disabled="busy" @click="confirming = null">No</button>
                    </template>
                    <template v-else>
                      <button type="button" class="danger" :disabled="busy" :aria-label="`Rotate ${token.scope} token ${token.id}`" @click="confirming = `rotate-${token.id}`">Rotate</button>
                      <button type="button" class="danger" :disabled="busy" :aria-label="`Revoke ${token.scope} token ${token.id}`" @click="confirming = `revoke-${token.id}`">Revoke</button>
                    </template>
                  </div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <p v-if="toggleRevoked" class="actions">
          <button type="button" class="secondary" :aria-expanded="showRevoked" @click="showRevoked = !showRevoked">{{ revokedToggleLabel }}</button>
        </p>

        <template v-if="!data.revoked_at">
          <h2>Add token</h2>
          <form class="admin-form" @submit.prevent="add">
            <label for="token-scope">Scope</label>
            <select id="token-scope" v-model="scope">
              <option value="write">write</option>
              <option value="read">read</option>
            </select>
            <label for="token-label">Label</label>
            <input id="token-label" v-model="label" type="text" maxlength="64" autocomplete="off" placeholder="optional" />
            <button type="submit" :disabled="busy">Add token</button>
          </form>

          <h2>Revoke device</h2>
          <p class="actions">
            <template v-if="confirming === 'device'">
              <span>Revoke {{ data.name }} and all its tokens?</span>
              <button type="button" class="danger" :disabled="busy" @click="revokeThisDevice">Yes</button>
              <button type="button" :disabled="busy" @click="confirming = null">No</button>
            </template>
            <button v-else type="button" class="danger" :disabled="busy" @click="confirming = 'device'">Revoke device</button>
          </p>
        </template>
      </template>
    </StateView>
  </section>
</template>

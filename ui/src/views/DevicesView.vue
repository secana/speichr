<script setup lang="ts">
import { computed, ref } from 'vue'
import { addDevice, fetchDevices } from '../api/client'
import type { CreatedDevice } from '../api/types'
import NewTokenPanel from '../components/NewTokenPanel.vue'
import StateView from '../components/StateView.vue'
import TimeAgo from '../components/TimeAgo.vue'
import { useResource } from '../composables'
import { formatAbsolute, formatBytes } from '../format'

const { data, error, loading, reload } = useResource(fetchDevices)
const devices = computed(() => data.value?.devices ?? [])
const empty = computed(() =>
  data.value && devices.value.length === 0
    ? 'No devices yet: add one with the form above.'
    : null,
)

const name = ref('')
const adding = ref(false)
const addError = ref<string | null>(null)
const write = ref(false)
const created = ref<CreatedDevice | null>(null)

async function add() {
  adding.value = true
  addError.value = null
  try {
    created.value = await addDevice(name.value.trim(), write.value)
    name.value = ''
    write.value = false
    await reload()
  } catch (cause) {
    addError.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    adding.value = false
  }
}
</script>

<template>
  <section>
    <h1>Devices</h1>
    <p class="muted">
      Machines that push builds or read with a token.
      <template v-if="data">Uploads, downloads and bytes count since {{ formatAbsolute(data.counted_since) }}.</template>
    </p>
    <NewTokenPanel v-if="created" :key="created.tokens.map((t) => t.id).join()" :tokens="created.tokens" :device="created.device.name" @done="created = null" />
    <form class="admin-form" @submit.prevent="add">
      <label for="device-name">Device name</label>
      <input id="device-name" v-model="name" type="text" required maxlength="64" pattern="[A-Za-z0-9._\-]{1,64}" autocomplete="off" />
      <label class="check"><input id="device-write" v-model="write" type="checkbox" /> Can push builds (write token)</label>
      <button type="submit" :disabled="adding">Add device</button>
      <p class="hint">1 to 64 letters, digits, <code>.</code>, <code>_</code> or <code>-</code>. Every device gets a read token; a write token is only for machines that push builds.</p>
      <p v-if="addError" class="form-error" role="alert">{{ addError }}</p>
    </form>
    <StateView :loading="loading" :error="error" :empty="empty" @retry="reload">
      <div class="table-wrap">
        <table>
          <thead>
            <tr>
              <th scope="col">Name</th>
              <th scope="col">State</th>
              <th scope="col">Last used</th>
              <th scope="col">Last push</th>
              <th scope="col" class="num">Pushes</th>
              <th scope="col" class="num">Uploaded</th>
              <th scope="col" class="num">Downloaded</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="device in devices" :key="device.id">
              <th scope="row"><RouterLink :to="`/devices/${device.id}`">{{ device.name }}</RouterLink></th>
              <td>
                <span v-if="device.revoked_at" class="badge badge-revoked" :title="`Revoked ${device.revoked_at}`">revoked</span>
                <span v-else class="badge badge-active">active</span>
              </td>
              <td><TimeAgo :iso="device.last_used_at" /></td>
              <td><TimeAgo :iso="device.last_push_at" /></td>
              <td class="num">{{ device.pushes.toLocaleString('en') }}</td>
              <td class="num">{{ formatBytes(device.activity.upload_nar_bytes) }}</td>
              <td class="num">{{ formatBytes(device.activity.downloads.nar_bytes) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </StateView>
  </section>
</template>

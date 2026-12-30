<script setup lang="ts">
import { computed, ref } from 'vue'
import { addAdminToken, fetchAdminTokens, fetchMe, revokeAdminToken } from '../api/client'
import type { CreatedAdminToken, Me } from '../api/types'
import NewTokenPanel from '../components/NewTokenPanel.vue'
import StateView from '../components/StateView.vue'
import TimeAgo from '../components/TimeAgo.vue'
import { useResource } from '../composables'

let account: Me | null = null
/** The development user has no stored account and so no admin tokens: nothing to fetch. */
async function load() {
  account ??= await fetchMe()
  return { me: account, tokens: account.has_account ? await fetchAdminTokens() : null }
}

const { data: loaded, error, loading, reload } = useResource(load)
const me = computed(() => loaded.value?.me ?? null)
const data = computed(() => loaded.value?.tokens ?? null)
const byToken = computed(() => loaded.value?.me.by_token === true)
const noAccount = computed(() => loaded.value?.me.has_account === false)

const label = ref('')
const created = ref<CreatedAdminToken | null>(null)
const actionError = ref<string | null>(null)
const busy = ref(false)
/** The id of the token that waits for a Yes or No. */
const confirming = ref<number | null>(null)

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

const add = () =>
  run(async () => {
    created.value = await addAdminToken(label.value.trim() || null)
    label.value = ''
  })

const revoke = (id: number) => run(() => revokeAdminToken(id))

const describe = (id: number, tokenLabel: string | null) => (tokenLabel ? `"${tokenLabel}"` : `token ${id}`)
</script>

<template>
  <section>
    <h1>Account</h1>
    <dl v-if="me" class="facts">
      <div><dt>Name</dt><dd>{{ me.name }}</dd></div>
      <div><dt>Display name</dt><dd>{{ me.display_name ?? '' }}</dd></div>
    </dl>

    <h2>Admin tokens <span v-if="data" class="count">{{ data.tokens.length }}</span></h2>
    <NewTokenPanel v-if="created" :key="created.id" :tokens="[created]" @done="created = null">
      For <code>speichr device</code> and scripts: set <code>SPEICHR_ADMIN__TOKEN</code> (or
      <code>[admin] token</code>) where the command runs. It acts as you while you are an admin.
    </NewTokenPanel>
    <p v-if="actionError" class="form-error" role="alert">{{ actionError }}</p>
    <StateView :loading="loading" :error="error" @retry="reload">
      <p v-if="noAccount" class="muted">This user has no stored account and so no admin tokens.</p>
      <template v-else-if="data">
        <p v-if="data.tokens.length === 0" class="muted">You have no admin token.</p>
        <div v-else class="table-wrap">
          <table>
            <thead>
              <tr>
                <th scope="col">Label</th>
                <th scope="col">Created</th>
                <th scope="col">Last used</th>
                <th scope="col">State</th>
                <th scope="col">Actions</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="token in data.tokens" :key="token.id">
                <th scope="row">{{ token.label ?? `token ${token.id}` }}</th>
                <td><TimeAgo :iso="token.created_at" /></td>
                <td><TimeAgo :iso="token.last_used_at" /></td>
                <td>
                  <span v-if="token.revoked_at" class="badge badge-revoked" :title="`Revoked ${token.revoked_at}`">revoked</span>
                  <span v-else class="badge badge-active">active</span>
                </td>
                <td>
                  <div v-if="!token.revoked_at" class="actions">
                    <template v-if="confirming === token.id">
                      <span>Revoke {{ describe(token.id, token.label) }}?</span>
                      <button type="button" class="danger" :disabled="busy" @click="revoke(token.id)">Yes</button>
                      <button type="button" :disabled="busy" @click="confirming = null">No</button>
                    </template>
                    <button v-else type="button" class="danger" :disabled="busy" :aria-label="`Revoke ${describe(token.id, token.label)}`" @click="confirming = token.id">Revoke</button>
                  </div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>

        <h2>Create admin token</h2>
        <p v-if="byToken" class="muted">
          You logged in with an admin token, which cannot create others. Run
          <code>speichr user token create {{ me?.name }}</code> on the server.
        </p>
        <form v-else class="admin-form" @submit.prevent="add">
          <label for="admin-token-label">Label</label>
          <input id="admin-token-label" v-model="label" type="text" maxlength="64" autocomplete="off" placeholder="optional" />
          <button type="submit" :disabled="busy">Create token</button>
        </form>
      </template>
    </StateView>
  </section>
</template>

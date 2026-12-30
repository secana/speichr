<script setup lang="ts">
import { computed, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { loginWithToken } from '../api/client'

const route = useRoute()
const router = useRouter()
const token = ref('')
const error = ref<string | null>(null)
const busy = ref(false)

/** A path of this server; everything else, also `//host`, is the start page. */
const next = computed(() => {
  const wanted = route.query.next
  return typeof wanted === 'string' && /^\/(?![/\\])/.test(wanted) ? wanted : '/'
})

async function logIn() {
  busy.value = true
  error.value = null
  try {
    await loginWithToken(token.value.trim())
    await router.replace(next.value)
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <section>
    <h1>Log in</h1>
    <form class="admin-form" @submit.prevent="logIn">
      <label for="login-token">Admin token</label>
      <input id="login-token" v-model="token" type="password" required autocomplete="current-password" />
      <button type="submit" :disabled="busy">Log in</button>
      <p class="hint">
        Create one on the server with <code>speichr user add-service &lt;name&gt;</code> and
        <code>speichr user token create &lt;name&gt;</code>.
      </p>
      <p v-if="error" class="form-error" role="alert">{{ error }}</p>
    </form>
  </section>
</template>

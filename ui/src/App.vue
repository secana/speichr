<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { access, fetchMe, logout, navigation } from './api/client'
import type { Me } from './api/types'
import LogoMark from './components/LogoMark.vue'
import StateView from './components/StateView.vue'

const route = useRoute()
const me = ref<Me | null>(null)
const error = ref<string | null>(null)
const loading = ref(false)
const isPublic = computed(() => route.meta.public === true)
const isAdmin = computed(() => me.value?.admin === true && !access.forbidden)
const label = computed(() => me.value?.display_name || me.value?.name || '')

async function loadMe() {
  loading.value = true
  error.value = null
  try {
    me.value = await fetchMe()
    access.forbidden = false
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause)
  } finally {
    loading.value = false
  }
}

async function logOut() {
  try {
    const answer = await logout()
    navigation.assign(answer.redirect ?? '/logged-out')
  } catch (cause) {
    error.value = cause instanceof Error ? cause.message : String(cause)
  }
}

// Also when the app starts on a public page and a link leads to one that needs the session
watch(
  isPublic,
  (open) => {
    if (!open && !me.value && !loading.value) void loadMe()
  },
  { immediate: true },
)
</script>

<template>
  <a class="skip-link" href="#content">Skip to content</a>
  <header class="site-header">
    <div class="wrap bar">
      <RouterLink to="/" class="brand"><LogoMark />speichr</RouterLink>
      <nav v-if="isAdmin" aria-label="Sections">
        <RouterLink to="/" exact-active-class="current">Overview</RouterLink>
        <RouterLink to="/devices" active-class="current">Devices</RouterLink>
        <RouterLink to="/paths" active-class="current">Paths</RouterLink>
      </nav>
      <div v-if="isAdmin" class="account">
        <RouterLink to="/account" active-class="current" data-test="account">{{ label }}</RouterLink>
        <button type="button" class="link-button" @click="logOut">Log out</button>
      </div>
    </div>
  </header>
  <main id="content" class="wrap">
    <RouterView v-if="isPublic || isAdmin" :key="$route.path" />
    <section v-else-if="me">
      <h1>No access</h1>
      <p>
        You are logged in as {{ label }}, but you are not an admin of this cache. An admin can
        grant the role with <code>speichr user grant {{ me.name }}</code>.
      </p>
      <button type="button" @click="logOut">Log out</button>
    </section>
    <StateView v-else :loading="loading" :error="error" :empty="null" @retry="loadMe" />
  </main>
</template>

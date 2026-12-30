<script setup lang="ts">
import LogoMark from './LogoMark.vue'

defineProps<{
  loading: boolean
  error: string | null
  /** Explains an empty result; the slot is hidden while it is set. */
  empty?: string | null
}>()

defineEmits<{ retry: [] }>()
</script>

<template>
  <div v-if="error" class="state state-error" role="alert">
    <p class="state-title">Something went wrong</p>
    <p>{{ error }}</p>
    <button type="button" @click="$emit('retry')">Retry</button>
  </div>
  <div v-else-if="loading" class="state" role="status" aria-live="polite">
    <LogoMark loading :size="40" />
    <span class="sr-only">Loading</span>
  </div>
  <div v-else-if="empty" class="state state-empty">
    <LogoMark variant="outline" :size="64" />
    <p>{{ empty }}</p>
  </div>
  <slot v-else />
</template>

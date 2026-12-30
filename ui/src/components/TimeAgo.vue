<script setup lang="ts">
import { formatAbsolute, formatRelative } from '../format'

defineProps<{ iso: string | null }>()
</script>

<template>
  <time v-if="iso" :datetime="iso" :title="formatAbsolute(iso)">{{ formatRelative(iso) }}</time>
  <span v-else class="muted">never</span>
</template>

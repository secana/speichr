<script setup lang="ts">
import { computed } from 'vue'
import { splitStorePath } from '../format'

const props = defineProps<{ storePath: string }>()
const parts = computed(() => splitStorePath(props.storePath))
</script>

<template>
  <RouterLink class="store-path" :to="`/paths/${parts.hash}`" :title="storePath">
    <span class="path-name">{{ parts.name || parts.hash }}</span>
    <code class="hash">{{ parts.hash.slice(0, 8) }}</code>
  </RouterLink>
</template>

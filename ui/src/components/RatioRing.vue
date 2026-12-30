<script setup lang="ts">
import { computed } from 'vue'
import { formatPercent } from '../format'

const props = defineProps<{ ratio: number | null }>()

const RADIUS = 42
const CIRCUMFERENCE = 2 * Math.PI * RADIUS
const dash = computed(() => `${(props.ratio ?? 0) * CIRCUMFERENCE} ${CIRCUMFERENCE}`)
</script>

<template>
  <svg class="ring" viewBox="0 0 100 100" role="img" :aria-label="ratio === null ? 'No requests yet' : `Hit ratio ${formatPercent(ratio * 100)}`">
    <circle class="ring-track" cx="50" cy="50" :r="RADIUS" />
    <circle v-if="ratio !== null" class="ring-value" cx="50" cy="50" :r="RADIUS" :stroke-dasharray="dash" transform="rotate(-90 50 50)" />
    <text x="50" y="50" class="ring-text" text-anchor="middle" dominant-baseline="central">
      {{ ratio === null ? 'n/a' : formatPercent(ratio * 100) }}
    </text>
  </svg>
</template>

<script setup lang="ts">
import { computed } from 'vue'

export interface Segment {
  label: string
  value: number
  tone: 'own' | 'upstream' | 'miss'
}

const props = defineProps<{ segments: Segment[]; total: number; label: string }>()

const widths = computed(() =>
  props.segments.map((s) => ({
    ...s,
    width: props.total > 0 ? Math.min(100, (s.value / props.total) * 100) : 0,
  })),
)
</script>

<template>
  <div class="meter" role="img" :aria-label="label">
    <span
      v-for="seg in widths"
      :key="seg.label"
      :class="['meter-seg', `tone-${seg.tone}`]"
      :style="{ width: `${seg.width}%` }"
    ></span>
  </div>
</template>

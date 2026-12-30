<script setup lang="ts">
withDefaults(defineProps<{ size?: number; variant?: 'filled' | 'outline'; loading?: boolean }>(), {
  size: 28,
  variant: 'filled',
  loading: false,
})

// The same shapes as ui/public/favicon.svg; change them together.
const CORE = '73.0,60.0 66.5,71.3 53.5,71.3 47.0,60.0 53.5,48.7 66.5,48.7'
/** Six chevrons pointing inward to the core, clockwise from the top. */
const CHEVRONS = [
  '46.6,16.0 60.0,36.0 73.4,16.0',
  '91.4,26.4 80.8,48.0 104.8,49.7',
  '104.8,70.3 80.8,72.0 91.4,93.6',
  '73.4,104.0 60.0,84.0 46.6,104.0',
  '28.6,93.6 39.2,72.0 15.2,70.3',
  '15.2,49.7 39.2,48.0 28.6,26.4',
]
</script>

<template>
  <svg
    class="logo-mark"
    :class="{ outline: variant === 'outline', loading }"
    :width="size"
    :height="size"
    viewBox="0 0 120 120"
    aria-hidden="true"
    focusable="false"
  >
    <polygon class="core" :points="CORE" />
    <polyline
      v-for="(points, i) in CHEVRONS"
      :key="i"
      class="chevron"
      :class="i % 2 === 0 ? 'a' : 'b'"
      :style="{ '--i': i }"
      :points="points"
    />
  </svg>
</template>

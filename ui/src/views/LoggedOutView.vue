<script setup lang="ts">
import { loginUrl } from '../api/client'
</script>

<template>
  <section>
    <h1>You are logged out.</h1>
    <p><a :href="loginUrl('/')">Log in</a></p>
  </section>
</template>

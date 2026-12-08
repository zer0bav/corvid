<script setup lang="ts">
import { useRoute } from "vue-router";
const route = useRoute();
</script>

<template>
  <div class="soon">
    <h2>{{ route.meta.label }}</h2>
    <p class="dim">This page is planned for milestone {{ route.meta.soon }}. See ROADMAP.md.</p>
  </div>
</template>

<style scoped>
.soon { padding: 24px; }
h2 { margin: 0 0 8px; font-weight: 600; }
</style>

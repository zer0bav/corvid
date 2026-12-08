<script setup lang="ts">
import { onMounted, ref } from "vue";
import { gql } from "../lib/api";

const runtime = ref<{ version: string; platform: string } | null>(null);
onMounted(async () => (runtime.value = (await gql("{ runtime { version platform } }")).runtime));
</script>

<template>
  <div class="settings">
    <section>
      <h3>CA certificate</h3>
      <p class="dim">Install this certificate as a trusted root in your browser or OS to intercept HTTPS traffic.</p>
      <div class="row">
        <a href="ca.crt"><button class="primary">Download PEM</button></a>
        <a href="ca.der"><button>Download DER</button></a>
      </div>
    </section>
    <section>
      <h3>Proxy</h3>
      <p class="dim">Point your client at <span class="mono">{{ location.host }}</span> (HTTP proxy). The proxy and this UI share the port.</p>
    </section>
    <section v-if="runtime">
      <h3>About</h3>
      <p class="mono dim">Corvid {{ runtime.version }} · {{ runtime.platform }}</p>
    </section>
  </div>
</template>

<script lang="ts">
export default { computed: { location: () => window.location } };
</script>

<style scoped>
.settings { padding: 16px 24px; max-width: 760px; }
section { border: 1px solid var(--line); background: var(--bg-1); padding: 12px 16px; margin-bottom: 12px; }
h3 { margin: 0 0 6px; font-weight: 600; }
.row { display: flex; gap: 8px; }
</style>

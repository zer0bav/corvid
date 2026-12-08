<script setup lang="ts">
import { onMounted, ref } from "vue";
import { NAV } from "./nav";
import { gql } from "./lib/api";
import { currentProject, refreshProject } from "./lib/project";

const version = ref("");
const error = ref("");

onMounted(async () => {
  try {
    version.value = (await gql<{ runtime: { version: string } }>("{ runtime { version } }")).runtime.version;
    await refreshProject();
  } catch (e) {
    error.value = String(e);
  }
});
</script>

<template>
  <div class="shell">
    <aside class="side">
      <div class="brand">corvid</div>
      <nav>
        <div v-for="g in NAV" :key="g.label" class="group">
          <div class="group-label">{{ g.label }}</div>
          <RouterLink v-for="i in g.items" :key="i.path" :to="i.path" class="item" :class="{ soon: i.soon }">
            <span>{{ i.label }}</span>
            <span v-if="i.soon" class="tag">{{ i.soon }}</span>
          </RouterLink>
        </div>
      </nav>
      <div class="foot dim">v{{ version }}</div>
    </aside>
    <div class="main">
      <header class="top">
        <RouterLink to="/projects" class="project">
          <span class="dim">Project</span> {{ currentProject?.name ?? "—" }}
        </RouterLink>
        <span class="spacer" />
        <span v-if="error" class="error">{{ error }}</span>
        <a class="dim" href="ca.crt">CA certificate</a>
      </header>
      <main class="content"><RouterView /></main>
    </div>
  </div>
</template>

<style scoped>
.shell { display: grid; grid-template-columns: 200px 1fr; height: 100%; }
.side { background: var(--bg-1); border-right: 1px solid var(--line); display: flex; flex-direction: column; min-height: 0; }
.brand { padding: 12px 14px; font-weight: 700; letter-spacing: .5px; color: var(--accent); border-bottom: 1px solid var(--line); }
nav { flex: 1; overflow-y: auto; padding: 6px 0; }
.group-label { padding: 10px 14px 4px; font-size: 11px; text-transform: uppercase; letter-spacing: .8px; color: var(--fg-faint); }
.item { display: flex; justify-content: space-between; align-items: center; padding: 5px 14px; color: var(--fg); text-decoration: none; border-left: 2px solid transparent; }
.item:hover { background: var(--bg-2); }
.item.router-link-active { background: var(--bg-2); border-left-color: var(--accent); }
.item.soon span:first-child { color: var(--fg-dim); }
.tag { font-size: 10px; color: var(--fg-faint); border: 1px solid var(--line); padding: 0 4px; }
.foot { padding: 8px 14px; border-top: 1px solid var(--line); font-size: 11px; }
.main { display: flex; flex-direction: column; min-width: 0; min-height: 0; }
.top { display: flex; align-items: center; gap: 12px; height: 38px; padding: 0 12px; border-bottom: 1px solid var(--line); background: var(--bg-1); }
.top a { text-decoration: none; color: var(--fg); }
.spacer { flex: 1; }
.content { flex: 1; min-height: 0; }
</style>

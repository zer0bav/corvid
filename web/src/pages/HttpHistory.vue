<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { decodeBlob, gql, subscribe } from "../lib/api";
import { bytes, curl, statusClass, time } from "../lib/format";
import { currentProject } from "../lib/project";

interface Row {
  id: string; method: string; host: string; port: number; path: string; query: string; isTls: boolean;
  length: number; fileExtension: string | null; source: string; createdAt: number;
  response: { id: string; statusCode: number; length: number; roundtripTime: number } | null;
}

const FIELDS = `id method host port path query isTls length fileExtension source createdAt
  response { id statusCode length roundtripTime }`;
const PAGE = 500;

const rows = ref<Row[]>([]); // ascending by id
const count = ref(0);
const olderCursor = ref<string | null>(null);
const hasOlder = ref(false);
const filter = ref("");
const applied = ref("");
const error = ref("");
const selectedId = ref<string | null>(null);
const detail = ref<{ req: string; resp: string; row: Row } | null>(null);
const splitPct = ref(55);

const shown = computed(() => [...rows.value].reverse());

function filterVar() {
  return applied.value.trim() ? { code: applied.value } : null;
}

async function load() {
  error.value = "";
  try {
    const d = await gql(
      `query($last:Int,$filter:HTTPQLInput){ requests(last:$last, filter:$filter){
        edges{ cursor node{ ${FIELDS} } } pageInfo{ hasPreviousPage startCursor } count{ value } } }`,
      { last: PAGE, filter: filterVar() },
    );
    rows.value = d.requests.edges.map((e: any) => e.node);
    count.value = d.requests.count.value;
    hasOlder.value = d.requests.pageInfo.hasPreviousPage;
    olderCursor.value = d.requests.pageInfo.startCursor;
  } catch (e: any) {
    error.value = e.message;
    rows.value = [];
    count.value = 0;
    hasOlder.value = false;
  }
}

async function loadOlder() {
  if (!olderCursor.value) return;
  const d = await gql(
    `query($last:Int,$before:String,$filter:HTTPQLInput){ requests(last:$last, before:$before, filter:$filter){
      edges{ node{ ${FIELDS} } } pageInfo{ hasPreviousPage startCursor } } }`,
    { last: PAGE, before: olderCursor.value, filter: filterVar() },
  );
  rows.value = [...d.requests.edges.map((e: any) => e.node), ...rows.value];
  hasOlder.value = d.requests.pageInfo.hasPreviousPage;
  olderCursor.value = d.requests.pageInfo.startCursor;
}

function apply() {
  applied.value = filter.value;
}

let unsubs: (() => void)[] = [];
function listen() {
  unsubs.forEach((u) => u());
  const vars = { filter: filterVar() };
  unsubs = [
    subscribe(`subscription($filter:HTTPQLInput){ createdRequest(filter:$filter){ requestEdge{ node{ ${FIELDS} } } } }`, vars, (d: any) => {
      const n: Row = d.createdRequest.requestEdge.node;
      if (!rows.value.some((r) => r.id === n.id)) {
        rows.value.push(n);
        count.value++;
      }
    }),
    subscribe(`subscription($filter:HTTPQLInput){ updatedRequest(filter:$filter){ requestEdge{ node{ ${FIELDS} } } } }`, vars, (d: any) => {
      const n: Row = d.updatedRequest.requestEdge.node;
      const i = rows.value.findIndex((r) => r.id === n.id);
      if (i >= 0) rows.value[i] = n;
      else { rows.value.push(n); count.value++; }
      if (selectedId.value === n.id) select(n);
    }),
  ];
}

async function select(r: Row) {
  selectedId.value = r.id;
  const d = await gql(`query($id:ID!){ request(id:$id){ raw response{ raw } } }`, { id: r.id });
  if (selectedId.value !== r.id) return;
  detail.value = { row: r, req: decodeBlob(d.request?.raw), resp: decodeBlob(d.request?.response?.raw) };
}

function onKey(e: KeyboardEvent) {
  if (!["ArrowUp", "ArrowDown"].includes(e.key) || (e.target as HTMLElement).tagName === "INPUT") return;
  const list = shown.value;
  const i = list.findIndex((r) => r.id === selectedId.value);
  const next = list[e.key === "ArrowDown" ? Math.min(i + 1, list.length - 1) : Math.max(i - 1, 0)];
  if (next) { e.preventDefault(); select(next); document.getElementById(`row-${next.id}`)?.scrollIntoView({ block: "nearest" }); }
}

function copyCurl() {
  if (!detail.value) return;
  const r = detail.value.row;
  navigator.clipboard.writeText(curl(detail.value.req, r.isTls, r.host, r.port));
}

function startDrag(e: MouseEvent) {
  const box = (e.currentTarget as HTMLElement).parentElement!.getBoundingClientRect();
  const move = (m: MouseEvent) => (splitPct.value = Math.min(85, Math.max(15, ((m.clientY - box.top) / box.height) * 100)));
  const up = () => { window.removeEventListener("mousemove", move); window.removeEventListener("mouseup", up); };
  window.addEventListener("mousemove", move);
  window.addEventListener("mouseup", up);
}

watch(applied, () => { load(); listen(); });
watch(() => currentProject.value?.id, () => { selectedId.value = null; detail.value = null; load(); listen(); });
onMounted(() => { load(); listen(); window.addEventListener("keydown", onKey); });
onUnmounted(() => { unsubs.forEach((u) => u()); window.removeEventListener("keydown", onKey); });
</script>

<template>
  <div class="page">
    <div class="toolbar">
      <input v-model="filter" class="mono filter" placeholder='HTTPQL, e.g. req.host.cont:"api" AND resp.code.gte:400' @keydown.enter="apply" />
      <button @click="apply">Apply</button>
      <button v-if="applied" @click="filter = ''; apply()">Clear</button>
      <span class="dim">{{ count }} requests</span>
    </div>
    <div v-if="error" class="error mono">{{ error }}</div>
    <div class="split">
      <div class="table-wrap" :style="{ height: detail ? splitPct + '%' : '100%' }">
        <table class="grid mono">
          <colgroup>
            <col style="width:64px" /><col style="width:180px" /><col style="width:70px" /><col />
            <col style="width:150px" /><col style="width:60px" /><col style="width:80px" /><col style="width:70px" />
            <col style="width:55px" /><col style="width:85px" /><col style="width:165px" />
          </colgroup>
          <thead><tr>
            <th>ID</th><th>Host</th><th>Method</th><th>Path</th><th>Query</th><th>Status</th>
            <th>Length</th><th>RTT</th><th>Ext</th><th>Source</th><th>Created</th>
          </tr></thead>
          <tbody>
            <tr v-for="r in shown" :id="`row-${r.id}`" :key="r.id" :class="{ selected: r.id === selectedId }" @click="select(r)">
              <td class="dim">{{ r.id }}</td>
              <td :title="`${r.isTls ? 'https' : 'http'}://${r.host}:${r.port}`">{{ r.host }}</td>
              <td>{{ r.method }}</td>
              <td :title="r.path">{{ r.path }}</td>
              <td class="dim" :title="r.query">{{ r.query }}</td>
              <td :class="statusClass(r.response?.statusCode)">{{ r.response?.statusCode ?? "…" }}</td>
              <td>{{ bytes(r.response?.length) }}</td>
              <td class="dim">{{ r.response ? r.response.roundtripTime + " ms" : "" }}</td>
              <td class="dim">{{ r.fileExtension ?? "" }}</td>
              <td class="dim">{{ r.source.toLowerCase() }}</td>
              <td class="dim">{{ time(r.createdAt) }}</td>
            </tr>
          </tbody>
        </table>
        <div v-if="hasOlder" class="more"><button @click="loadOlder">Load older</button></div>
        <div v-if="!rows.length && !error" class="empty dim">
          No requests yet. Set your browser's proxy to this address and install the
          <a href="ca.crt">CA certificate</a>.
        </div>
      </div>
      <template v-if="detail">
        <div class="handle" @mousedown.prevent="startDrag" />
        <div class="detail">
          <section>
            <header>
              <span>Request</span>
              <span class="dim mono">{{ detail.row.isTls ? "https" : "http" }}://{{ detail.row.host }}:{{ detail.row.port }}</span>
              <span class="spacer" />
              <button @click="copyCurl">Copy as cURL</button>
            </header>
            <pre class="mono">{{ detail.req }}</pre>
          </section>
          <section>
            <header>
              <span>Response</span>
              <span v-if="detail.row.response" :class="statusClass(detail.row.response.statusCode)">{{ detail.row.response.statusCode }}</span>
            </header>
            <pre class="mono">{{ detail.resp || "Waiting for response…" }}</pre>
          </section>
        </div>
      </template>
    </div>
  </div>
</template>

<style scoped>
.filter { flex: 1; }
.split { flex: 1; min-height: 0; display: flex; flex-direction: column; }
.table-wrap { overflow: auto; min-height: 0; }
tbody tr { cursor: default; }
.more { padding: 8px; text-align: center; }
.empty { padding: 24px; }
.handle { height: 5px; background: var(--line); cursor: row-resize; flex: none; }
.handle:hover { background: var(--accent); }
.detail { flex: 1; min-height: 0; display: grid; grid-template-columns: 1fr 1fr; }
section { display: flex; flex-direction: column; min-width: 0; min-height: 0; border-right: 1px solid var(--line); }
section header { display: flex; gap: 10px; align-items: center; padding: 6px 10px; background: var(--bg-1); border-bottom: 1px solid var(--line); }
.spacer { flex: 1; }
pre { flex: 1; margin: 0; padding: 10px; overflow: auto; white-space: pre-wrap; word-break: break-all; }
</style>

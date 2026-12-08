<script setup lang="ts">
import { onMounted, ref } from "vue";
import { gql } from "../lib/api";
import { bytes } from "../lib/format";
import { currentProject, refreshProject } from "../lib/project";

interface Project { id: string; name: string; size: number; createdAt: string; updatedAt: string; temporary: boolean }

const projects = ref<Project[]>([]);
const name = ref("");
const error = ref("");
const renaming = ref<string | null>(null);
const newName = ref("");

async function load() {
  projects.value = (await gql<{ projects: Project[] }>("{ projects { id name size createdAt updatedAt temporary } }")).projects;
}

function userError(e: any): string {
  return e ? ({ NameTakenUserError: "Name already taken", UnknownIdUserError: "Unknown project" } as any)[e.__typename] ?? e.code ?? e.__typename : "";
}

async function run(fn: () => Promise<any>) {
  error.value = "";
  try {
    const err = await fn();
    if (err) error.value = userError(err);
  } catch (e: any) {
    error.value = e.message;
  }
  await load();
  await refreshProject();
}

const create = () =>
  run(async () => {
    if (!name.value.trim()) return null;
    const d = await gql(`mutation($input:CreateProjectInput!){ createProject(input:$input){ project{ id } error{ __typename } } }`, {
      input: { name: name.value.trim(), temporary: false },
    });
    if (!d.createProject.error) name.value = "";
    return d.createProject.error;
  });
const select = (id: string) =>
  run(async () => (await gql(`mutation($id:ID!){ selectProject(id:$id){ error{ __typename } } }`, { id })).selectProject.error);
const rename = (id: string) =>
  run(async () => {
    const d = await gql(`mutation($id:ID!,$name:String!){ renameProject(id:$id,name:$name){ error{ __typename } } }`, { id, name: newName.value });
    renaming.value = null;
    return d.renameProject.error;
  });
const remove = (p: Project) =>
  confirm(`Delete project "${p.name}" and all its data?`) &&
  run(async () => (await gql(`mutation($id:ID!){ deleteProject(id:$id){ error{ __typename ... on OtherUserError{ code } } } }`, { id: p.id })).deleteProject.error);

onMounted(load);
</script>

<template>
  <div class="page">
    <div class="toolbar">
      <input v-model="name" placeholder="New project name" @keydown.enter="create" />
      <button class="primary" @click="create">Create</button>
      <span v-if="error" class="error">{{ error }}</span>
    </div>
    <div class="list">
      <table class="grid">
        <thead><tr><th>Name</th><th style="width:110px">Size</th><th style="width:220px">Created</th><th style="width:260px"></th></tr></thead>
        <tbody>
          <tr v-for="p in projects" :key="p.id" :class="{ selected: p.id === currentProject?.id }">
            <td>
              <template v-if="renaming === p.id">
                <input v-model="newName" @keydown.enter="rename(p.id)" @keydown.esc="renaming = null" />
              </template>
              <template v-else>{{ p.name }} <span v-if="p.id === currentProject?.id" class="dim">(current)</span></template>
            </td>
            <td class="mono">{{ bytes(p.size) }}</td>
            <td class="mono dim">{{ p.createdAt.slice(0, 19).replace("T", " ") }}</td>
            <td class="actions">
              <button v-if="p.id !== currentProject?.id" @click="select(p.id)">Select</button>
              <button @click="renaming = p.id; newName = p.name">Rename</button>
              <button v-if="p.id !== currentProject?.id" class="danger" @click="remove(p)">Delete</button>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </div>
</template>

<style scoped>
.list { overflow: auto; }
.actions { display: flex; gap: 6px; justify-content: flex-end; }
</style>

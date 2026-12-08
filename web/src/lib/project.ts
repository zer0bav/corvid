import { ref } from "vue";
import { gql } from "./api";

export interface ProjectInfo { id: string; name: string }
export const currentProject = ref<ProjectInfo | null>(null);

export async function refreshProject() {
  const d = await gql<{ currentProject: { project: ProjectInfo } | null }>("{ currentProject { project { id name } } }");
  currentProject.value = d.currentProject?.project ?? null;
}

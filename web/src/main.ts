import { createApp } from "vue";
import { createRouter, createWebHashHistory } from "vue-router";
import App from "./App.vue";
import { NAV } from "./nav";
import HttpHistory from "./pages/HttpHistory.vue";
import Projects from "./pages/Projects.vue";
import Settings from "./pages/Settings.vue";
import Soon from "./pages/Soon.vue";
import "./style.css";

const pages: Record<string, unknown> = { "/history": HttpHistory, "/projects": Projects, "/settings": Settings };
const routes = NAV.flatMap((g) => g.items).map((i) => ({
  path: i.path,
  component: (pages[i.path] ?? Soon) as any,
  meta: { label: i.label, soon: i.soon },
}));

const router = createRouter({ history: createWebHashHistory(), routes: [{ path: "/", redirect: "/history" }, ...routes] });
createApp(App).use(router).mount("#app");

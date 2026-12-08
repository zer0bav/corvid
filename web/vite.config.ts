import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";

// `npm run dev` proxies the API to a running corvid (default 127.0.0.1:8081).
const api = process.env.CORVID_API ?? "http://127.0.0.1:8081";

export default defineConfig({
  plugins: [vue()],
  base: "./",
  server: {
    proxy: {
      "/graphql": api,
      "/ws/graphql": { target: api.replace(/^http/, "ws"), ws: true },
      "/ca.crt": api,
      "/ca.der": api,
    },
  },
  build: { outDir: "dist", emptyOutDir: true, sourcemap: false },
});

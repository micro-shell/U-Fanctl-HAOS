import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";
import Components from "unplugin-vue-components/vite";
import { NaiveUiResolver } from "unplugin-vue-components/resolvers";

const isHaos = process.env.UFANCTL_TARGET === "haos";

export default defineConfig({
  base: isHaos ? "./" : process.env.NODE_ENV === "development" ? "/" : "/app/u-fanctl/",
  plugins: [vue(), Components({ resolvers: [NaiveUiResolver()] })],
  server: process.env.NODE_ENV === "development" ? {
    host: "0.0.0.0",
    proxy: { "/api": { target: "http://127.0.0.1:3233", changeOrigin: true, secure: false, ws: true } },
  } : undefined,
  build: { outDir: "../wwwroot", emptyOutDir: true },
});

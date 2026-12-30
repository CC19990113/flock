import { resolve } from "node:path";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";
import { desktopStyles } from "./styleDefaults";

const host = process.env.TAURI_DEV_HOST;
const daemonTarget = process.env.FLOCK_DAEMON_URL || "http://127.0.0.1:47200";

export default defineConfig({
  plugins: [desktopStyles(), react(), tailwindcss()],
  resolve: {
    alias: {
      "@": resolve(__dirname, "./src"),
    },
  },
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    host: host || "127.0.0.1",
    proxy: {
      "/api": { target: daemonTarget, changeOrigin: true },
      "/webhooks": { target: daemonTarget, changeOrigin: true },
      "/healthz": { target: daemonTarget, changeOrigin: true },
      "/mcp": { target: daemonTarget, changeOrigin: true },
      "/ws": {
        target: daemonTarget.replace(/^http/, "ws"),
        ws: true,
        changeOrigin: true,
      },
    },
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      ignored: ["**/src-tauri/**"],
    },
  },
  build: {
    outDir: "dist",
    target: ["es2022", "safari15"],
  },
});

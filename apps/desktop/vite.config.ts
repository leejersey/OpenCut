import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { targetsWindows, toWindowsText } from "./platformText";

const host = process.env.TAURI_DEV_HOST;

export default defineConfig({
  plugins: [
    react(),
    targetsWindows() && {
      name: "opencut-windows-text",
      enforce: "pre" as const,
      transform: (code: string, id: string) => (/[\\/]src[\\/].*\.tsx?$/.test(id) ? toWindowsText(code) : null),
    },
  ],
  clearScreen: false,
  server: {
    port: 5173,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 5174,
        }
      : undefined,
    watch: {
      ignored: ["**/src-tauri/**"],
    },
  },
});

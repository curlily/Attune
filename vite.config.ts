import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

// Node's environment, without pulling in all of Node's types.
declare const process: { env: Record<string, string | undefined> };

// Tauri loads the dev server from the port `npm run tauri dev` picked
// (scripts/tauri.mjs; 1420 by default), and the built files from `dist`.
export default defineConfig({
  plugins: [svelte()],
  clearScreen: false,
  server: {
    port: Number(process.env.VITE_PORT) || 1420,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**", "**/target/**", "**/core/**", "**/server/**", "**/protocol/**"] },
  },
  build: {
    target: "es2022",
    // The main window and the overlay window are separate pages.
    rollupOptions: {
      input: { main: "index.html", overlay: "overlay.html" },
    },
    outDir: "dist",
    emptyOutDir: true,
  },
});

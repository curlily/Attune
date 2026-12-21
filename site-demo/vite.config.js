// Builds the site's demos into site/demo.js, which holds its own CSS, so the
// published folder still needs no build step. The result is committed.
import { defineConfig, transformWithEsbuild } from "vite";
import react from "@vitejs/plugin-react";

/** Put the stylesheet inside the script, as chat.js fetches one file, and
 *  minify it all (Vite leaves the whitespace in for libraries). */
const oneFile = {
  name: "one-file",
  enforce: "post",
  async generateBundle(_, bundle) {
    const sheet = Object.values(bundle).find((file) => file.fileName.endsWith(".css"));
    const script = Object.values(bundle).find((file) => file.isEntry);
    const { code } = await transformWithEsbuild(script.code, "demo.js", { minify: true });
    script.code = `document.head.append(Object.assign(document.createElement("style"),{textContent:${JSON.stringify(sheet.source)}}));${code}`;
    delete bundle[sheet.fileName];
  },
};

export default defineConfig({
  plugins: [react(), oneFile],
  define: { "process.env.NODE_ENV": '"production"' },
  server: { fs: { allow: [".."] } },
  build: {
    outDir: "../site",
    emptyOutDir: false,
    lib: { entry: "src/main.tsx", formats: ["es"], fileName: () => "demo.js" },
  },
});

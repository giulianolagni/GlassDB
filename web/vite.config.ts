import { fileURLToPath } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  resolve: {
    alias: {
      "@wasm": fileURLToPath(
        new URL("../crates/wasm/pkg/glassdb_wasm.js", import.meta.url),
      ),
    },
  },
  server: {
    fs: {
      allow: [".."],
    },
  },
});

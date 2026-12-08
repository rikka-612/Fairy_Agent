// Dev-only: builds preview.html (src/preview.tsx) into a static folder for UI checks
// in a plain browser, against Tauri's IPC mocks. Not used by the app build.
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  build: {
    outDir: process.env.PREVIEW_OUT || "preview-dist",
    emptyOutDir: true,
    rollupOptions: { input: "preview.html" },
  },
});

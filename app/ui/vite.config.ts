import { fileURLToPath } from "node:url";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

const r = (path: string) => fileURLToPath(new URL(path, import.meta.url));

// Multi-page: main window (index), splash (520x340), tray mini-window.
// In the browser (no Tauri) the mock transport serves simulated data.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: { port: 5173, strictPort: true },
  build: {
    target: "es2022",
    rollupOptions: {
      input: {
        main: r("./index.html"),
        splash: r("./splash.html"),
        tray: r("./tray.html"),
        dialog: r("./dialog.html"),
        finish: r("./finish.html"),
      },
    },
  },
});

import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  // Two E2E harness scripts are node programs run by `npm run test:e2e*`
  // (one drives a browser, one allocates ports and spawns children) — not
  // vitest suites, even though their names end in `.test.mjs`. Vitest collected
  // them, failed the run on import, and took `npm test` / `ci` with it.
  test: {
    exclude: [
      "**/node_modules/**",
      "**/dist/**",
      "src-tauri/**",
      "scripts/e2e/composer_guard.test.mjs",
      "scripts/e2e/isolation.test.mjs",
    ],
  },
  server: {
    port: 1420,
    strictPort: true,
    host: "127.0.0.1",
    watch: {
      ignored: ["**/src-tauri/**", "**/target/**", "**/.cache/**", "**/*.log", "**/*.exe"],
    },
  },
});

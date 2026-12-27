import { defineConfig, devices } from "@playwright/test";

const URL = "http://localhost:4173";

/** Roda contra o bundle de produção: exige `wasm-pack build` e `npm run build` antes. */
export default defineConfig({
  testDir: "./e2e",
  forbidOnly: !!process.env.CI,
  reporter: [["list"]],
  use: { baseURL: URL, trace: "retain-on-failure" },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
  webServer: {
    command: "npm run preview -- --port 4173 --strictPort",
    url: URL,
    // Nunca testar um servidor (e um bundle) que já estava no ar.
    reuseExistingServer: false,
  },
});

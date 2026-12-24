import { execFileSync } from "node:child_process";
import { defineConfig } from "@playwright/test";

// Explicit PORT wins (e.g., CI pinning 4173); otherwise pick a free ephemeral localhost port once
// in the coordinator process and propagate it via process.env so workers share the exact same URL.
function resolvePort(): number {
  if (process.env.PORT) return Number(process.env.PORT);
  const out = execFileSync(
    process.execPath,
    [
      "-e",
      "const net=require('node:net');const s=net.createServer();s.listen(0,'127.0.0.1',()=>{process.stdout.write(String(s.address().port));s.close();});",
    ],
    { encoding: "utf8" },
  );
  const resolved = Number(out.trim());
  process.env.PORT = String(resolved);
  return resolved;
}

const port = resolvePort();

export default defineConfig({
  testDir: "./e2e",
  workers: 1,
  timeout: 120_000,
  expect: { timeout: 30_000 },
  use: { baseURL: `http://127.0.0.1:${port}`, reducedMotion: "reduce" },
  webServer: {
    command: "bun run preview",
    url: `http://127.0.0.1:${port}/hyperliquid/`,
    env: { NEXT_PUBLIC_BASE_PATH: "/hyperliquid", PORT: String(port) },
    reuseExistingServer: false,
  },
});

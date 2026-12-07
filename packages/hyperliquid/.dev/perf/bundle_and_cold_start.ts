/**
 * Offline bundle-size (minified, gzip, brotli) and cold-start import latency (Node & Bun)
 * benchmark across the root barrel and key subpath entry points of the published `dist/` build.
 *
 * Usage:
 *   bun run .dev/perf/bundle_and_cold_start.ts [--samples 11] [--out /path/to/report.json]
 *
 * @module
 */

import { existsSync } from "node:fs";
import { mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { brotliCompressSync, gzipSync } from "node:zlib";
import { build as esbuild } from "esbuild";
import { build as buildPackage } from "../build/build.ts";

const ROOT_DIR = resolve(import.meta.dir, "../..");
const DIST_DIR = join(ROOT_DIR, "dist");

const ENTRY_POINTS = [
  ".",
  "./signing",
  "./utils",
  "./transport/http",
  "./transport/websocket",
  "./api/info/client",
  "./api/info/allMids",
  "./api/exchange/client",
  "./api/exchange/order",
  "./api/subscription/client",
  "./api/subscription/allMids",
  "./actions/order",
] as const;

const EXTERNAL_DEPS = ["valibot", "@noble/hashes/*", "@noble/curves/*", "hash-wasm", "tiny-secp256k1"];

function flagValue(name: string): string | undefined {
  const index = Bun.argv.indexOf(`--${name}`);
  return index >= 0 && index + 1 < Bun.argv.length ? Bun.argv[index + 1] : undefined;
}

function percentile(values: readonly number[], p: number): number {
  const sorted = [...values].sort((a, b) => a - b);
  const idx = Math.min(sorted.length - 1, Math.floor((sorted.length - 1) * p));
  return Number(sorted[idx]!.toFixed(2));
}

async function measureColdImport(runtime: string, specifier: string, cwd: string): Promise<number> {
  const script = `const start = performance.now(); await import(${JSON.stringify(specifier)}); console.log(performance.now() - start);`;
  const child = Bun.spawn([runtime, "--input-type=module", "-e", script], { cwd, stderr: "inherit" });
  const [stdout, exitCode] = await Promise.all([new Response(child.stdout).text(), child.exited]);
  if (exitCode !== 0) throw new Error(`Cold import of ${specifier} failed under ${runtime} (exit ${exitCode})`);
  return Number(stdout.trim());
}

async function main(): Promise<void> {
  const samples = Number(flagValue("samples") ?? "11");
  if (!Number.isSafeInteger(samples) || samples < 1) {
    throw new RangeError(`--samples must be a positive integer, got ${flagValue("samples")}`);
  }
  const outPath = flagValue("out");

  if (!existsSync(join(DIST_DIR, "package.json"))) {
    console.log("dist/ missing; building published package first...");
    await buildPackage();
  }

  const consumerDir = await mkdtemp(join(tmpdir(), "hl-bundle-cold-"));
  try {
    await mkdir(join(consumerDir, "node_modules", "@bloxwap"), { recursive: true });
    await symlink(DIST_DIR, join(consumerDir, "node_modules", "@bloxwap", "hyperliquid"), "dir");
    await writeFile(join(consumerDir, "package.json"), '{"type":"module"}\n');

    const rows: {
      entry: string;
      minBytes: number;
      gzipBytes: number;
      brotliBytes: number;
      nodeMedianMs: number;
      nodeP95Ms: number;
      bunMedianMs: number;
      bunP95Ms: number;
    }[] = [];

    const timings = new Map<string, { node: number[]; bun: number[] }>();
    const sizes = new Map<string, { minBytes: number; gzipBytes: number; brotliBytes: number }>();

    for (const entry of ENTRY_POINTS) {
      const specifier = entry === "." ? "@bloxwap/hyperliquid" : `@bloxwap/hyperliquid${entry.slice(1)}`;
      const bundle = await esbuild({
        stdin: { contents: `export * from ${JSON.stringify(specifier)};`, resolveDir: consumerDir },
        bundle: true,
        write: false,
        format: "esm",
        platform: "neutral",
        minify: true,
        external: EXTERNAL_DEPS,
      });
      const bytes = bundle.outputFiles[0]!.contents;
      sizes.set(entry, {
        minBytes: bytes.length,
        gzipBytes: gzipSync(bytes).length,
        brotliBytes: brotliCompressSync(bytes).length,
      });
      timings.set(entry, { node: [], bun: [] });
    }

    // Alternate across entry points each round so machine jitter spreads evenly.
    for (let round = 0; round < samples; round++) {
      for (const entry of ENTRY_POINTS) {
        const specifier = entry === "." ? "@bloxwap/hyperliquid" : `@bloxwap/hyperliquid${entry.slice(1)}`;
        const slot = timings.get(entry)!;
        slot.node.push(await measureColdImport("node", specifier, consumerDir));
        slot.bun.push(await measureColdImport(process.execPath, specifier, consumerDir));
      }
    }

    for (const entry of ENTRY_POINTS) {
      const size = sizes.get(entry)!;
      const slot = timings.get(entry)!;
      rows.push({
        entry,
        ...size,
        nodeMedianMs: percentile(slot.node, 0.5),
        nodeP95Ms: percentile(slot.node, 0.95),
        bunMedianMs: percentile(slot.bun, 0.5),
        bunP95Ms: percentile(slot.bun, 0.95),
      });
    }

    console.log(
      `\n# Bundle Size & Cold-Start Import Report (${samples} samples, Node ${process.versions.node}, Bun ${Bun.version})\n`,
    );
    console.table(rows);

    if (outPath !== undefined) {
      await writeFile(
        outPath,
        `${JSON.stringify({ node: process.versions.node, bun: Bun.version, samples, results: rows }, null, 2)}\n`,
      );
      console.log(`Wrote ${outPath}`);
    }
  } finally {
    await rm(consumerDir, { recursive: true, force: true });
  }
}

await main();

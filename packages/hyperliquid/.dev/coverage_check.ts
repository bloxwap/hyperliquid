/**
 * Enforces 100.00% line and function coverage across every executable module under `src/`,
 * counting unimported files so dead or untested modules cannot silently hide from LCOV.
 *
 * Usage:
 *   bun run .dev/coverage_check.ts
 *   bun run .dev/coverage_check.ts --lcov /path/to/lcov.info
 *
 * @module
 */

import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { Glob } from "bun";
import ts from "typescript";

const ROOT_DIR: string = resolve(fileURLToPath(import.meta.url), "../..");

interface FileCoverage {
  file: string;
  linesFound: number;
  linesHit: number;
  funcsFound: number;
  funcsHit: number;
  uncoveredLines: number[];
}

/** Whether a `.ts` source file emits any executable JavaScript statements (vs. pure types). */
function hasRuntimeCode(source: string, fileName: string): boolean {
  const result = ts.transpileModule(source, {
    fileName,
    compilerOptions: {
      target: ts.ScriptTarget.ESNext,
      module: ts.ModuleKind.ESNext,
      verbatimModuleSyntax: true,
    },
  });
  const stripped = result.outputText
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/\/\/[^\n]*/g, "")
    .replace(/export\s*\{\s*\}\s*;?/g, "")
    .trim();
  return stripped.length > 0;
}

/** Parses Bun's LCOV report into per-file line and function coverage totals for `src/`. */
function parseLcov(text: string): Map<string, FileCoverage> {
  const byFile = new Map<string, FileCoverage>();
  for (const rawRecord of text.split("end_of_record")) {
    const record = rawRecord.trim();
    if (!record) continue;
    let file = "";
    let linesFound = 0;
    let linesHit = 0;
    let funcsFound = 0;
    let funcsHit = 0;
    const uncoveredLines: number[] = [];
    for (const line of record.split("\n")) {
      if (line.startsWith("SF:")) {
        file = line.slice(3).replaceAll("\\", "/");
      } else if (line.startsWith("DA:")) {
        const comma = line.indexOf(",");
        const lineNo = Number(line.slice(3, comma));
        const hits = Number(line.slice(comma + 1));
        linesFound++;
        if (hits > 0) linesHit++;
        else uncoveredLines.push(lineNo);
      } else if (line.startsWith("FNF:")) {
        funcsFound = Number(line.slice(4));
      } else if (line.startsWith("FNH:")) {
        funcsHit = Number(line.slice(4));
      }
    }
    if (!file.startsWith("src/")) continue;
    byFile.set(file, { file, linesFound, linesHit, funcsFound, funcsHit, uncoveredLines });
  }
  return byFile;
}

async function main(): Promise<void> {
  const args = Bun.argv.slice(2);
  const lcovFlag = args.indexOf("--lcov");
  let lcovPath = lcovFlag >= 0 ? args[lcovFlag + 1] : undefined;
  let tempDir: string | undefined;

  try {
    if (!lcovPath) {
      tempDir = await mkdtemp(join(tmpdir(), "hl-cov-"));
      const child = Bun.spawn(
        [
          process.execPath,
          "test",
          "--parallel",
          "tests/",
          "--timeout",
          "30000",
          "--coverage",
          "--coverage-reporter=lcov",
          "--coverage-dir",
          tempDir,
        ],
        {
          cwd: ROOT_DIR,
          env: { ...process.env, HL_OFFLINE: "1" },
          stdout: "inherit",
          stderr: "inherit",
        },
      );
      const exitCode = await child.exited;
      if (exitCode !== 0) {
        console.error(`\nCoverage test run failed with exit code ${exitCode}.`);
        process.exit(exitCode);
      }
      lcovPath = join(tempDir, "lcov.info");
    }

    const lcovText = await Bun.file(lcovPath).text();
    const coverage = parseLcov(lcovText);

    const allSourceFiles = [...new Glob("**/*.ts").scanSync({ cwd: join(ROOT_DIR, "src") })]
      .map((f) => `src/${f.replaceAll("\\", "/")}`)
      .sort();

    let totalLinesFound = 0;
    let totalLinesHit = 0;
    let totalFuncsFound = 0;
    let totalFuncsHit = 0;
    let typeOnlyCount = 0;
    let instrumentedCount = 0;

    const unimportedExecutable: string[] = [];
    const incompleteFiles: FileCoverage[] = [];

    for (const file of allSourceFiles) {
      const entry = coverage.get(file);
      if (entry === undefined) {
        const source = await Bun.file(join(ROOT_DIR, file)).text();
        if (hasRuntimeCode(source, file)) {
          unimportedExecutable.push(file);
        } else {
          typeOnlyCount++;
        }
        continue;
      }
      instrumentedCount++;
      totalLinesFound += entry.linesFound;
      totalLinesHit += entry.linesHit;
      totalFuncsFound += entry.funcsFound;
      totalFuncsHit += entry.funcsHit;
      if (entry.linesHit < entry.linesFound || entry.funcsHit < entry.funcsFound) {
        incompleteFiles.push(entry);
      }
    }

    const linePct = totalLinesFound === 0 ? 100 : (totalLinesHit / totalLinesFound) * 100;
    const funcPct = totalFuncsFound === 0 ? 100 : (totalFuncsHit / totalFuncsFound) * 100;

    console.log(
      `\nSDK src/**/*.ts coverage: ${totalLinesHit}/${totalLinesFound} lines (${linePct.toFixed(2)}%), ` +
        `${totalFuncsHit}/${totalFuncsFound} functions (${funcPct.toFixed(2)}%) ` +
        `across ${allSourceFiles.length} files (${instrumentedCount} instrumented, ${typeOnlyCount} type-only, ` +
        `${unimportedExecutable.length} unimported executable).`,
    );

    if (unimportedExecutable.length > 0) {
      console.error(`\nUnimported executable source files (${unimportedExecutable.length}):`);
      for (const file of unimportedExecutable) console.error(`  - ${file}`);
    }

    if (incompleteFiles.length > 0) {
      console.error(`\nFiles below 100% coverage (${incompleteFiles.length}):`);
      for (const f of incompleteFiles.sort((a, b) => b.uncoveredLines.length - a.uncoveredLines.length)) {
        const uncovFns = f.funcsFound - f.funcsHit;
        const lineList = f.uncoveredLines.length > 0 ? ` lines [${f.uncoveredLines.join(",")}]` : "";
        const fnText = uncovFns > 0 ? ` (${uncovFns} uncovered fn${uncovFns === 1 ? "" : "s"})` : "";
        console.error(
          `  - ${f.file}: ${f.linesHit}/${f.linesFound} lines, ${f.funcsHit}/${f.funcsFound} funcs${fnText}${lineList}`,
        );
      }
    }

    if (unimportedExecutable.length > 0 || incompleteFiles.length > 0) {
      process.exit(1);
    }

    console.log("PASS: 100.00% line and function coverage across all src/**/*.ts files.");
  } finally {
    if (tempDir !== undefined) await rm(tempDir, { recursive: true, force: true });
  }
}

await main();

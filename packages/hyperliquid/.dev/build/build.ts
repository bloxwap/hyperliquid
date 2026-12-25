/**
 * Emits the publishable npm package into `dist/`.
 *
 * The SDK's `package.json` deliberately points its `exports` at TypeScript sources so Bun, the tests and the
 * JSDoc examples can consume the SDK without a build step. npm consumers need real JavaScript and declaration files,
 * so this script emits declarations with `tsrs`, bundles the JavaScript with esbuild, and writes a second,
 * publish-only manifest whose `exports` point at the emitted `.js`/`.d.ts` files.
 *
 * The JavaScript is bundled rather than emitted file-for-file because module count, not code size, dominated
 * start-up: `tsc`'s one-file-per-module output made Node load ~95 modules for an info-only consumer (21.5 ms) and
 * ~255 for the root barrel (59.4 ms). Each entry point is bundled with code splitting, so modules shared between
 * entry points land in shared chunks and stay single instances — process-wide state such as the keccak provider,
 * the nonce manager, the shared WebSocket quota and the error classes behind `instanceof` checks is never
 * duplicated across subpath imports. Dependencies stay external: inlining them would duplicate a consumer's own
 * copy of `valibot` and bypass the semver ranges in the manifest.
 *
 * @example
 * ```sh
 * bun run .dev/build/build.ts
 * ```
 *
 * @module
 */

import { existsSync } from "node:fs";
import { copyFile, cp, mkdir, mkdtemp, readdir, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, dirname, join, relative as pathRelative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { build as esbuild } from "esbuild";
import ts from "typescript";

// --- Layout ------------------------------------------------------------------

/** SDK package root, derived from this file's location so the script is runnable from any working directory. */
const ROOT_DIR: string = resolve(fileURLToPath(import.meta.url), "../../..");

/** Output directory of the publishable package. Recreated from scratch on every run. */
const DIST_DIR: string = join(ROOT_DIR, "dist");

/** Build-only compiler configuration (emit enabled, tests excluded). See `./tsconfig.build.json`. */
const BUILD_TSCONFIG: string = join(ROOT_DIR, ".dev/build/tsconfig.build.json");

/** Consumer-facing documentation shipped inside the npm tarball. */
const COPIED_FILES: readonly string[] = ["README.md", "LICENSE"];

/** Root manifest keys copied verbatim into the emitted manifest. */
const INHERITED_KEYS = [
  "name",
  "version",
  "description",
  "license",
  "type",
  "sideEffects",
  "keywords",
  "homepage",
  "bugs",
  "repository",
  "engines",
  "publishConfig",
  "dependencies",
  "optionalDependencies",
] as const;

// --- Types -------------------------------------------------------------------

/**
 * The subset of the root `package.json` this script reads.
 *
 * Only the fields that end up in the emitted manifest are typed; everything else (`scripts`, `devDependencies`, the
 * `//`-prefixed documentation keys) is intentionally dropped.
 */
interface RootManifest {
  /** Package name, shared with the emitted manifest. */
  name: string;
  /** Package version, shared with the emitted manifest. Also the version CI publishes. */
  version: string;
  /** Entry points, keyed by subpath and pointing at TypeScript sources. Rewritten to emitted files. */
  exports: Record<string, string>;
  /** Remaining inherited fields, copied without inspection. */
  [key: string]: unknown;
}

// --- Steps -------------------------------------------------------------------

/**
 * Reads and minimally validates the root `package.json`.
 *
 * @returns The parsed root manifest.
 * @throws If `exports` is missing or maps a subpath to anything other than a single `./src/*.ts` string.
 */
async function readRootManifest(): Promise<RootManifest> {
  const manifest = (await Bun.file(join(ROOT_DIR, "package.json")).json()) as RootManifest;
  if (typeof manifest.exports !== "object" || manifest.exports === null) {
    throw new Error("Root package.json has no `exports` map to mirror.");
  }
  for (const [subpath, target] of Object.entries(manifest.exports)) {
    if (typeof target !== "string" || !target.startsWith("./src/") || !target.endsWith(".ts")) {
      throw new Error(`Root export "${subpath}" must be a "./src/*.ts" string, got: ${JSON.stringify(target)}`);
    }
  }
  return manifest;
}

/** Resolves the locally installed `tsrs` compiler binary, falling back to `bunx`. */
function tsrsCommand(args: string[]): string[] {
  const localBin = join(ROOT_DIR, "node_modules", ".bin", "tsrs");
  return existsSync(localBin) ? [localBin, ...args] : ["bunx", "tsrs", ...args];
}

/**
 * Emits declaration files for `src/` into `dist/` (JavaScript is emitted by {@linkcode bundleSources}).
 *
 * @throws If the compiler reports any diagnostic; its output is streamed to this process' stdio.
 */
async function emitDeclarations(): Promise<void> {
  const compiler = Bun.spawn(tsrsCommand(["--project", BUILD_TSCONFIG]), {
    cwd: ROOT_DIR,
    stdio: ["inherit", "inherit", "inherit"],
  });
  const code = await compiler.exited;
  if (code !== 0) throw new Error(`tsrs exited with code ${code}`);
}

/**
 * Bundles every export entry point into `dist/` as ESM, with shared modules split into `dist/_chunks/`.
 *
 * Entry files keep their source-relative paths (`src/api/info/client.ts` → `dist/api/info/client.js`), so they sit
 * next to the declaration files `tsrs` emits for them. Bare specifiers — the dependencies, and the optional ones
 * loaded through dynamic `import()` — stay external. `platform: "neutral"` because the SDK runs in browsers as well
 * as Node and Bun, and reaches Node built-ins only through runtime feature checks.
 *
 * esbuild rather than `Bun.build`: Bun 1.4's code splitting emitted an entry that re-exported a binding from a
 * chunk it never imported (`export { AbstractWalletError }` in `dist/mod.js`), which Node rejects at link time.
 *
 * @param root - The parsed root manifest, whose `exports` targets are the entry points.
 * @returns The number of JavaScript files written.
 * @throws If the bundler reports any error.
 */
async function bundleSources(root: RootManifest): Promise<number> {
  // Per-operation entry points would force the client bundles into hundreds of tiny chunks.
  // Bundle pure operation/schema code separately, but externalize every identity/state boundary
  // to one shared core so mixed entry points keep instanceof, nonce, and action ownership intact.
  const core = [
    "_errors.ts",
    "_base.ts",
    "api/_errors.ts",
    "api/_schemas.ts",
    "signing/mod.ts",
    "signing/_canonicalize.ts",
    "transport/_base.ts",
    "transport/_wire.ts",
    "transport/runtime.ts",
    "api/info/_methods/_base/_options.ts",
    "api/info/_methods/_base/_pagination.ts",
    "api/exchange/_methods/_base/_action.ts",
    "api/exchange/_methods/_base/_wallet.ts",
    "api/exchange/_methods/_base/_shell.ts",
    "api/exchange/_methods/_base/_nonce.ts",
    "api/exchange/_methods/_base/_dispatch.ts",
    "api/exchange/_methods/_base/execute.ts",
    "actions/_canonical.ts",
    "actions/execution.ts",
    "api/subscription/_methods/fastAssetCtxs.ts",
    "api/subscription/_methods/l2.ts",
    "api/subscription/_methods/_base/_compressed.ts",
    "api/subscription/_methods/_base/_identity.ts",
    "api/subscription/_methods/_base/_tracking.ts",
  ];
  const coreFiles = new Map<string, { group: string; exports: string }>();
  const aggregators = new Map<string, string>();
  const coreModules = await Promise.all(
    core.map(async (name, index) => {
      const file = join(ROOT_DIR, "src", name);
      const group = [
        "_errors.ts",
        "api/_errors.ts",
        "transport/_base.ts",
        "transport/_wire.ts",
        "transport/runtime.ts",
      ].includes(name)
        ? "runtime"
        : name === "_base.ts"
          ? "validation"
          : name === "api/_schemas.ts"
            ? "schemas"
            : name === "api/info/_methods/_base/_options.ts"
              ? "info-options"
              : name === "api/info/_methods/_base/_pagination.ts"
                ? "info-pagination"
                : name === "api/exchange/_methods/_base/_action.ts"
                  ? "action-base"
                  : name === "signing/mod.ts"
                    ? "signing"
                    : ["actions/_canonical.ts", "signing/_canonicalize.ts"].includes(name)
                      ? "canonical"
                      : ["api/subscription/_methods/fastAssetCtxs.ts", "api/subscription/_methods/l2.ts"].includes(name)
                        ? "subscriptions"
                        : name === "api/subscription/_methods/_base/_compressed.ts"
                          ? "subscription-compressed"
                          : [
                                "api/subscription/_methods/_base/_identity.ts",
                                "api/subscription/_methods/_base/_tracking.ts",
                              ].includes(name)
                            ? "subscription-tracking"
                            : "exchange";
      const names = Object.keys(await import(file));
      return { index, file, group, names };
    }),
  );
  for (const { index, file, group, names } of coreModules) {
    const aliases = names.map((value) => ({ value, alias: `m${index}_${value}` }));
    const exports = aliases.map(({ value, alias }) => `${alias} as ${value}`).join(", ");
    coreFiles.set(file, { group, exports });
    aggregators.set(
      group,
      (aggregators.get(group) ?? "") +
        `export { ${aliases.map(({ value, alias }) => `${value} as ${alias}`).join(", ")} } from ${JSON.stringify(file)};\n`,
    );
  }
  // Loaded only through a dynamic import, which `splitting: false` would otherwise inline as 225 KB
  // of base64 into every narrow entry that reaches the raw-key wallet.
  const embeddedSigner = join(ROOT_DIR, "src/signing/_secp256k1Embedded.ts");
  aggregators.set("secp256k1", `export { loadEmbeddedSecp256k1 } from ${JSON.stringify(embeddedSigner)};\n`);
  const primary: string[] = [];
  const narrow: string[] = [];
  const coreProxyWrites: Promise<void>[] = [];
  for (const target of new Set(Object.values(root.exports))) {
    const file = join(ROOT_DIR, target);
    const shared = coreFiles.get(file);
    if (shared) {
      const output = join(DIST_DIR, target.slice("./src/".length).replace(/\.ts$/, ".js"));
      const specifier = pathRelative(dirname(output), join(DIST_DIR, "_core", `${shared.group}.js`));
      coreProxyWrites.push(
        mkdir(dirname(output), { recursive: true }).then(() =>
          writeFile(
            output,
            `export { ${shared.exports} } from ${JSON.stringify(specifier.startsWith(".") ? specifier : `./${specifier}`)};\n`,
          ),
        ),
      );
    } else if (
      /\/api\/[^/]+\/_methods\/[^/]+\.ts$/.test(file) ||
      /\/actions\/(?!mod\.ts|orderBatcher\.ts)[^/]+\.ts$/.test(file)
    ) {
      narrow.push(file);
    } else primary.push(file);
  }
  const common = {
    outbase: join(ROOT_DIR, "src"),
    tsconfig: BUILD_TSCONFIG,
    bundle: true,
    format: "esm" as const,
    platform: "neutral" as const,
    target: "es2024",
    packages: "external" as const,
    entryNames: "[dir]/[name]",
    // Keep readable identifiers while avoiding comment/whitespace and verbose syntax overhead at startup.
    minifyWhitespace: true,
    minifySyntax: true,
    metafile: true as const,
    logLevel: "warning" as const,
  };
  const externalCore: import("esbuild").Plugin = {
    name: "shared-sdk-core",
    setup(builder): void {
      builder.onResolve({ filter: /^\./ }, (args) => {
        const resolved = resolve(args.resolveDir, args.path);
        if (resolved === embeddedSigner) return { path: join(DIST_DIR, "_core/secp256k1.js"), external: true };
        return coreFiles.has(resolved)
          ? { path: resolved, namespace: "sdk-core-proxy", sideEffects: false }
          : undefined;
      });
      // Internal proxies give esbuild explicit names for external core exports, so
      // overlapping wildcard exports remain unambiguous and proxies add no runtime files.
      builder.onLoad({ filter: /.*/, namespace: "sdk-core-proxy" }, (args) => {
        const shared = coreFiles.get(args.path)!;
        return {
          contents: `export { ${shared.exports} } from ${JSON.stringify(join(DIST_DIR, "_core", `${shared.group}.js`))};`,
          loader: "js",
        };
      });
      builder.onResolve({ filter: /.*/, namespace: "sdk-core-proxy" }, (args) => ({
        path: args.path,
        external: true,
        sideEffects: false,
      }));
    },
  };
  const aggregateCore: import("esbuild").Plugin = {
    name: "aggregate-sdk-core",
    setup(builder): void {
      builder.onResolve({ filter: /^sdk-core:/ }, (args) => ({
        path: args.path.slice("sdk-core:".length),
        namespace: "sdk-core",
      }));
      builder.onLoad({ filter: /.*/, namespace: "sdk-core" }, (args) => ({
        contents: aggregators.get(args.path)!,
        loader: "js",
        resolveDir: ROOT_DIR,
      }));
    },
  };
  const [primaryOutput, narrowOutput] = await Promise.all([
    esbuild({
      ...common,
      entryPoints: [
        ...primary.map((file) => ({ in: file, out: pathRelative(join(ROOT_DIR, "src"), file).replace(/\.ts$/, "") })),
        ...[...aggregators.keys()].map((group) => ({ in: `sdk-core:${group}`, out: `_core/${group}` })),
      ],
      plugins: [aggregateCore],
      outdir: DIST_DIR,
      splitting: true,
      chunkNames: "_chunks/[name]-[hash]",
    }),
    esbuild({ ...common, entryPoints: narrow, outdir: DIST_DIR, splitting: false, plugins: [externalCore] }),
    ...coreProxyWrites,
  ]);
  const outputs = [primaryOutput, narrowOutput];
  const outputFiles = outputs.flatMap((output) => Object.keys(output.metafile.outputs));
  const stripped = new Set<string>();
  await Promise.all(
    outputFiles.map(async (file) => {
      const absolute = resolve(ROOT_DIR, file);
      const code = await Bun.file(absolute).text();
      const portable = code.replace(/(?:\bfrom\s*|\bimport\s*\(?\s*)"([^"\n]+)"/g, (match, specifier: string) => {
        if (!specifier.startsWith(`${DIST_DIR}/_core/`)) return match;
        const relative = pathRelative(dirname(absolute), specifier);
        return match.replace(
          JSON.stringify(specifier),
          JSON.stringify(relative.startsWith(".") ? relative : `./${relative}`),
        );
      });
      // The package promises sideEffects:false. esbuild's splitting emits bare chunk
      // imports for evaluation ordering, even when that entry uses none of their bindings.
      // Bundled consumers drop these already; unbundled Node/Bun consumers need the same
      // behavior to prevent an Info-only import from evaluating exchange/signing chunks.
      const isolated = portable.replace(/\bimport\s*"(\.{1,2}\/[^"\n]+)"\s*;/g, (match, specifier: string) => {
        const chunk = resolve(dirname(absolute), specifier);
        if (!chunk.startsWith(join(DIST_DIR, "_chunks"))) return match;
        stripped.add(chunk);
        return "";
      });
      if (isolated.includes(DIST_DIR)) throw new Error(`Non-portable SDK path in ${file}`);
      if (isolated !== code) await writeFile(absolute, isolated);
    }),
  );
  await Promise.all([...stripped].map((chunk) => assertDeferrable(chunk)));
  return coreProxyWrites.length + outputFiles.length;
}

/**
 * Fails the build if a chunk whose bare import {@linkcode bundleSources} removed could do observable work when it
 * evaluates.
 *
 * Removing `import "./_chunks/x.js"` defers that chunk until something imports one of its bindings, which is only
 * sound while evaluating it touches nothing but its own top-level bindings. Declarations pass; so do writes to, and
 * method calls on, a binding the chunk itself declares (`TABLE[0] = 25`, `seen.add(value)`), which is how esbuild
 * lowers module-local setup. Anything else at the top level — a bare call, a write to an imported or global binding,
 * a class static block — could register or patch state another module relies on, so it stops the build instead of
 * silently changing evaluation order. Variable initializers are not inspected: the sources keep them to value
 * construction, and a side effect hidden there would equally break the `sideEffects: false` promise for bundlers.
 *
 * @param chunk - Absolute path of an emitted chunk.
 * @throws If a top-level statement is not a declaration or a chunk-local write.
 */
async function assertDeferrable(chunk: string): Promise<void> {
  const source = ts.createSourceFile(chunk, await Bun.file(chunk).text(), ts.ScriptTarget.ESNext);
  const locals = new Set<string>();
  for (const statement of source.statements) {
    if (ts.isVariableStatement(statement)) {
      for (const { name } of statement.declarationList.declarations) if (ts.isIdentifier(name)) locals.add(name.text);
    } else if ((ts.isFunctionDeclaration(statement) || ts.isClassDeclaration(statement)) && statement.name) {
      locals.add(statement.name.text);
    }
  }
  for (const statement of source.statements) {
    if (
      ts.isImportDeclaration(statement) ||
      ts.isExportDeclaration(statement) ||
      ts.isFunctionDeclaration(statement) ||
      ts.isVariableStatement(statement) ||
      (ts.isClassDeclaration(statement) && !statement.members.some(ts.isClassStaticBlockDeclaration))
    ) {
      continue;
    }
    if (ts.isExpressionStatement(statement)) {
      const { expression } = statement;
      let target: ts.Expression | undefined;
      if (ts.isBinaryExpression(expression) && expression.operatorToken.kind === ts.SyntaxKind.EqualsToken) {
        target = expression.left;
      } else if (ts.isCallExpression(expression) && ts.isPropertyAccessExpression(expression.expression)) {
        target = expression.expression;
      }
      let owner = target;
      while (owner && (ts.isPropertyAccessExpression(owner) || ts.isElementAccessExpression(owner))) {
        owner = owner.expression;
      }
      if (owner !== target && owner && ts.isIdentifier(owner) && locals.has(owner.text)) continue;
    }
    throw new Error(
      `${pathRelative(DIST_DIR, chunk)} has a top-level side effect, so its bare import cannot be dropped: ${statement.getText(source).slice(0, 120)}`,
    );
  }
}

/**
 * Walks the emitted import closure of the read-only entry points (the Info client, single Info, Subscription,
 * and Explorer operations, the HTTP transport) and fails if any file in it defines signing or client code from
 * another family — the published counterpart of the source-level budgets in `.dev/import_graph_check.ts`.
 *
 * Full Node & Bun ESM linking + export-key parity across every emitted entry point is checked by
 * {@linkcode verifyConsumer} via `consumer.mjs` so the ~280 entry points are not imported twice in Node.
 *
 * @throws If a read-only closure reaches signing or client code.
 */
async function verifyReadOnlyClosures(): Promise<void> {
  const fileTextCache = new Map<string, Promise<string>>();
  const readText = (file: string): Promise<string> => {
    let pending = fileTextCache.get(file);
    if (pending === undefined) {
      pending = Bun.file(file).text();
      fileTextCache.set(file, pending);
    }
    return pending;
  };
  await Promise.all(
    [
      "api/info/client.js",
      "api/info/_methods/allMids.js",
      "api/subscription/_methods/allMids.js",
      "api/explorer/_methods/explorerBlock.js",
      "transport/http/mod.js",
    ].map(async (entry) => {
      const pending = [join(DIST_DIR, entry)];
      const seen = new Set<string>();
      while (pending.length) {
        const file = pending.pop()!;
        if (seen.has(file)) continue;
        seen.add(file);
        const code = await readText(file);
        if (
          /\b(?:function (?:signL1Action|createL1ActionHash)|class (?:ExchangeClient|SubscriptionClient))\b/.test(code)
        ) {
          throw new Error(`Read-only ${entry} evaluates exchange/subscription/signing code through ${file}`);
        }
        for (const match of code.matchAll(/\b(?:from\s*|import\s*)"(\.{1,2}\/[^"\n]+)"/g)) {
          pending.push(resolve(dirname(file), match[1]));
        }
      }
    }),
  );
}

/**
 * Rewrites relative `.ts` import specifiers to `.js` inside emitted declaration files.
 *
 * `rewriteRelativeImportExtensions` only rewrites the JavaScript emit; declaration files keep the original `.ts`
 * specifiers (TypeScript 5.9), which no consumer can resolve. Bare specifiers are left alone so the JSDoc examples
 * that import from `@bloxwap/hyperliquid/*` stay readable.
 *
 * @param dir - Directory to walk recursively.
 * @returns The number of declaration files rewritten.
 */
async function rewriteDeclarationExtensions(dir: string): Promise<number> {
  const entries = await readdir(dir, { withFileTypes: true });
  const counts = await Promise.all(
    entries.map(async (entry): Promise<number> => {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) return rewriteDeclarationExtensions(path);
      if (!entry.name.endsWith(".d.ts")) return 0;

      const source = await Bun.file(path).text();
      const patched = source.replace(/(from\s*"|import\s*\(\s*")(\.{1,2}\/[^"]*)\.ts(")/g, "$1$2.js$3");
      if (patched !== source) {
        await writeFile(path, patched);
        return 1;
      }
      return 0;
    }),
  );
  return counts.reduce((sum, n) => sum + n, 0);
}

/** Collects all `.d.ts` files under `dir`. */
async function listDeclarationFiles(dir: string): Promise<string[]> {
  const entries = await readdir(dir, { withFileTypes: true });
  const nested = await Promise.all(
    entries.map(async (entry): Promise<string[]> => {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) return listDeclarationFiles(path);
      return entry.name.endsWith(".d.ts") ? [path] : [];
    }),
  );
  return nested.flat();
}

/**
 * Deletes internal `_*.d.ts` declaration files that are unreachable from every public `exports`
 * entry point. `tsrs` emits a `.d.ts` for every source file, including private implementation
 * modules (e.g. `signing/_msgpack.d.ts`, `transport/_wire.d.ts`) that no public declaration
 * references and `dist/package.json` blocks consumers from importing directly.
 *
 * @param root - The parsed root manifest whose `exports` define the public `.d.ts` roots.
 * @returns The number of unreachable internal `.d.ts` files removed.
 */
async function pruneUnreachableDeclarations(root: RootManifest): Promise<number> {
  const reachable = new Set<string>();
  const pending: string[] = [];
  for (const target of new Set(Object.values(root.exports))) {
    const entry = join(DIST_DIR, target.slice("./src/".length).replace(/\.ts$/, ".d.ts"));
    if (existsSync(entry)) pending.push(entry);
  }
  while (pending.length > 0) {
    const file = pending.pop()!;
    if (reachable.has(file)) continue;
    reachable.add(file);
    const source = ts.createSourceFile(file, await Bun.file(file).text(), ts.ScriptTarget.ESNext, true);
    const specifiers: string[] = [];
    const visit = (node: ts.Node): void => {
      if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) {
        const mod = node.moduleSpecifier;
        if (mod && ts.isStringLiteral(mod)) specifiers.push(mod.text);
      } else if (
        ts.isImportTypeNode(node) &&
        ts.isLiteralTypeNode(node.argument) &&
        ts.isStringLiteral(node.argument.literal)
      ) {
        specifiers.push(node.argument.literal.text);
      }
      ts.forEachChild(node, visit);
    };
    ts.forEachChild(source, visit);
    for (const specifier of specifiers) {
      if (!specifier.startsWith(".")) continue;
      const target = resolve(dirname(file), specifier.replace(/\.js$/, ".d.ts"));
      if (existsSync(target) && !reachable.has(target)) pending.push(target);
    }
  }
  const allDts = await listDeclarationFiles(DIST_DIR);
  const toDelete = allDts.filter((file) => !reachable.has(file) && basename(file).startsWith("_"));
  await Promise.all(toDelete.map((file) => rm(file)));
  return toDelete.length;
}

/**
 * Translates a root export target (`./src/signing/mod.ts`) into an emitted-file conditions object.
 *
 * @param target - Root export target, relative to the SDK package root.
 * @returns `types`/`default` conditions relative to `dist/`.
 */
function toEmittedConditions(target: string): { types: string; default: string } {
  const base = target.slice("./src/".length, -".ts".length);
  return { types: `./${base}.d.ts`, default: `./${base}.js` };
}

/**
 * Writes `dist/package.json`: the root manifest minus dev-only fields, with `exports` remapped to emitted files.
 *
 * @param root - The parsed root manifest.
 */
async function writeDistManifest(root: RootManifest): Promise<void> {
  const manifest: Record<string, unknown> = {};
  for (const key of INHERITED_KEYS) {
    if (root[key] !== undefined) manifest[key] = root[key];
  }
  // ESM-only package: consumers resolve through `exports` alone, so no `main`/`module`/`types` fallbacks are emitted.
  // Hundreds of repetitive conditions enlarge package.json and slow Node's package-scope
  // lookup on every cold import. Source exports stay explicit and checked; published operation
  // families use the same file layout through compact patterns. Private underscore paths stay closed.
  const exports: Record<string, { types: string; default: string } | null> = {};
  for (const [subpath, target] of Object.entries(root.exports)) {
    if (target.includes("/_methods/") || subpath.startsWith("./actions/")) continue;
    exports[subpath] = toEmittedConditions(target);
  }
  for (const family of ["info", "exchange", "explorer", "subscription"]) {
    exports[`./api/${family}/*`] = {
      types: `./api/${family}/_methods/*.d.ts`,
      default: `./api/${family}/_methods/*.js`,
    };
    exports[`./api/${family}/_*`] = null;
  }
  exports["./actions/*"] = { types: "./actions/*.d.ts", default: "./actions/*.js" };
  exports["./actions/_*"] = null;
  manifest.exports = exports;

  await writeFile(join(DIST_DIR, "package.json"), `${JSON.stringify(manifest, null, 2)}\n`);
}

/** Copies the documentation files that ship inside the npm tarball into `dist/`. */
async function copyDocs(): Promise<void> {
  await Promise.all(COPIED_FILES.map((name) => copyFile(join(ROOT_DIR, name), join(DIST_DIR, name))));
}

/** Collects sorted runtime export keys for every source entry point once (reused by {@linkcode verifyConsumer}). */
async function collectSourceExports(root: RootManifest): Promise<Record<string, string[]>> {
  const pairs = await Promise.all(
    Object.entries(root.exports).map(async ([subpath, target]): Promise<[string, string[]]> => {
      const specifier = subpath === "." ? root.name : `${root.name}${subpath.slice(1)}`;
      const mod = (await import(join(ROOT_DIR, target))) as Record<string, unknown>;
      return [specifier, Object.keys(mod).sort()];
    }),
  );
  return Object.fromEntries(pairs);
}

/** Check public runtime resolution, shared state, and type inference after relocating the package. */
async function verifyConsumer(root: RootManifest, entries: Record<string, string[]>): Promise<void> {
  const consumer = await mkdtemp(join(tmpdir(), "hl-published-consumer-"));
  try {
    const modules = join(consumer, "node_modules");
    await mkdir(join(modules, "@bloxwap"), { recursive: true });
    await Promise.all([
      cp(DIST_DIR, join(modules, root.name), { recursive: true }),
      ...Object.keys(root.dependencies as Record<string, string>).map(async (name) => {
        const target = join(modules, name);
        await mkdir(dirname(target), { recursive: true });
        await symlink(join(ROOT_DIR, "node_modules", name), target, "dir");
      }),
      writeFile(join(consumer, "package.json"), '{"type":"module"}\n'),
      writeFile(join(consumer, "entries.json"), JSON.stringify(entries)),
      ...["consumer.ts", "consumer.mjs", "transport-only.mjs"].map((name) =>
        copyFile(join(ROOT_DIR, ".dev/build", name), join(consumer, name)),
      ),
    ]);
    const typecheck = (...resolution: string[]): string[] =>
      tsrsCommand(["consumer.ts", "--noEmit", "--strict", "--skipLibCheck", "--target", "es2024", ...resolution]);
    // Every resolution mode that honours `exports`: Node's two ESM modes, and the bundler mode that
    // Vite, esbuild, webpack and Bun projects use.
    const validationFreeEntries = ["transport/http", "transport/websocket", "signing"];
    const commands = [
      ...validationFreeEntries.map((entry) => ["node", "transport-only.mjs", `${root.name}/${entry}`]),
      ...validationFreeEntries.map((entry) => [process.execPath, "transport-only.mjs", `${root.name}/${entry}`]),
      ["node", "consumer.mjs"],
      [process.execPath, "consumer.mjs"],
      typecheck("--module", "nodenext"),
      typecheck("--module", "node16"),
      typecheck("--module", "esnext", "--moduleResolution", "bundler"),
    ];
    await Promise.all(
      commands.map(async (command) => {
        const child = Bun.spawn(command, { cwd: consumer, stdio: ["inherit", "inherit", "inherit"] });
        const code = await child.exited;
        if (code !== 0) throw new Error(`Published consumer failed: ${command.join(" ")} (exit ${code})`);
      }),
    );
  } finally {
    await rm(consumer, { recursive: true, force: true });
  }
}

// --- Entry point -------------------------------------------------------------

/**
 * Runs the full build: clean, emit declarations and bundle in parallel, verify read-only closures, fix declaration
 * specifiers, emit the manifest, copy docs, and verify the relocated consumer across Node, Bun, and TypeScript modes.
 *
 * @throws If any step fails; the process exit code is left to the caller.
 */
export async function build(): Promise<void> {
  const root = await readRootManifest();

  await rm(DIST_DIR, { recursive: true, force: true });
  await mkdir(DIST_DIR, { recursive: true });
  const [, bundled, entries] = await Promise.all([
    emitDeclarations(),
    bundleSources(root),
    collectSourceExports(root),
    writeDistManifest(root),
    copyDocs(),
  ]);
  const [rewritten] = await Promise.all([rewriteDeclarationExtensions(DIST_DIR), verifyReadOnlyClosures()]);
  const pruned = await pruneUnreachableDeclarations(root);
  await verifyConsumer(root, entries);

  console.log(
    `Built ${root.name}@${root.version} into dist/ (${bundled} JavaScript files, ${rewritten} declaration files rewritten, ${pruned} unreachable internal declarations pruned).`,
  );
}

if (import.meta.main) {
  await build();
}

/**
 * TypeScript type → JSON Schema converter.
 *
 * Uses {@link https://github.com/vega/ts-json-schema-generator | ts-json-schema-generator}
 * to convert type aliases, interfaces, and any other TypeScript type construct to JSON Schema.
 *
 * JSDoc tags are extracted automatically:
 * - Text:    `@description`, `@pattern`, `@format`, `@comment`
 * - Numeric: `@minimum`, `@maximum`, `@minLength`, `@maxLength`, `@minItems`, `@maxItems`,
 *            `@exclusiveMinimum`, `@exclusiveMaximum`, `@multipleOf`, `@minProperties`, `@maxProperties`
 * - Boolean: `@deprecated`, `@readOnly`, `@writeOnly`, `@uniqueItems`
 * - JSON:    `@default`, `@examples`, `@const`
 * - Special: `@nullable`, `@discriminator`
 *
 * Output format:
 * - JSON Schema Draft-07 with `definitions` and `#/definitions/` references
 * - Top-level `$ref` is unwrapped: the root schema is the type definition itself
 * - Shared types are placed in `definitions` and referenced via `$ref: "#/definitions/TypeName"`
 *
 * @example
 * ```ts
 * import { typeToJsonSchema } from "./typeToJsonSchema.ts";
 *
 * const schema = typeToJsonSchema("/path/to/file.ts", "MyResponse");
 * ```
 *
 * @module
 */

import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { type Config, createGenerator } from "ts-json-schema-generator";
import ts from "typescript";
import type { JsonSchema } from "./schemaCoverage.ts";

export type { JsonSchema } from "./schemaCoverage.ts";

// ============================================================
// Configuration
// ============================================================

/** Compiler options for the TypeScript program. */
const compilerOptions: ts.CompilerOptions = {
  target: ts.ScriptTarget.ESNext,
  module: ts.ModuleKind.ESNext,
  moduleResolution: ts.ModuleResolutionKind.Bundler,
  lib: ["lib.es2024.d.ts"],
  types: [],
  strict: true,
  noEmit: true,
  allowImportingTsExtensions: true,
  skipLibCheck: true,
};

/** Configuration for ts-json-schema-generator. */
const generatorConfig: Config = {
  skipTypeCheck: true,
  jsDoc: "extended",
  sortProps: false,
  strictTuples: true,
  additionalProperties: false,
  topRef: true,
  expose: "all",
};

// ============================================================
// Shared TypeScript Compiler Host & Program Cache
// ============================================================

let cachedHost: ts.CompilerHost | undefined;
let lastProgram: ts.Program | undefined;
const schemaCache = new Map<string, JsonSchema>();

// ============================================================
// Cross-Worker Disk Schema Cache
// ============================================================

const DISK_CACHE_VERSION = 1;
const DISK_CACHE_DIR = join(tmpdir(), "hyperliquid-schema-cache");
const SELF_PATH = fileURLToPath(import.meta.url);
const GENERATOR_VERSION: string = (
  createRequire(import.meta.url)("ts-json-schema-generator/package.json") as { version: string }
).version;
const CONFIG_HASH = createHash("sha256")
  .update(
    JSON.stringify({
      version: DISK_CACHE_VERSION,
      tsVersion: ts.version,
      generatorVersion: GENERATOR_VERSION,
      compilerOptions,
      generatorConfig,
    }),
  )
  .digest("hex");

interface DiskCacheEntry {
  configHash: string;
  deps: [filePath: string, size: number, mtimeMs: number][];
  schema: JsonSchema;
}

function getDiskCachePath(normalizedPath: string, typeName: string): string {
  const key = createHash("sha256").update(`${normalizedPath}\0${typeName}`).digest("hex");
  return join(DISK_CACHE_DIR, `${key}.json`);
}

function readDiskCache(cachePath: string): JsonSchema | undefined {
  try {
    const raw = readFileSync(cachePath, "utf8");
    const entry = JSON.parse(raw) as Partial<DiskCacheEntry>;
    if (entry.configHash !== CONFIG_HASH || !Array.isArray(entry.deps) || entry.deps.length === 0 || !entry.schema) {
      return undefined;
    }
    for (const [depPath, expectedSize, expectedMtimeMs] of entry.deps) {
      const st = statSync(depPath);
      if (st.size !== expectedSize || st.mtimeMs !== expectedMtimeMs) {
        return undefined;
      }
    }
    return entry.schema;
  } catch {
    return undefined;
  }
}

function writeDiskCache(cachePath: string, tsProgram: ts.Program, schema: JsonSchema): void {
  const tmpPath = `${cachePath}.${process.pid}.${Math.random().toString(36).slice(2)}.tmp`;
  try {
    const deps: DiskCacheEntry["deps"] = [];
    const selfStat = statSync(SELF_PATH);
    deps.push([SELF_PATH, selfStat.size, selfStat.mtimeMs]);
    for (const sf of tsProgram.getSourceFiles()) {
      if (tsProgram.isSourceFileDefaultLibrary(sf)) continue;
      const st = statSync(sf.fileName);
      deps.push([sf.fileName, st.size, st.mtimeMs]);
    }
    mkdirSync(DISK_CACHE_DIR, { recursive: true });
    const entry: DiskCacheEntry = { configHash: CONFIG_HASH, deps, schema };
    writeFileSync(tmpPath, JSON.stringify(entry), "utf8");
    renameSync(tmpPath, cachePath);
  } catch {
    try {
      rmSync(tmpPath, { force: true });
    } catch {
      // ignore cleanup errors
    }
  }
}

/**
 * Returns a shared `ts.CompilerHost` that memoizes parsed `SourceFile`s and filesystem probes
 * across `typeToJsonSchema` calls in the same process.
 */
function getCompilerHost(): ts.CompilerHost {
  if (cachedHost !== undefined) return cachedHost;
  const baseHost = ts.createCompilerHost(compilerOptions);
  const sourceFiles = new Map<string, ts.SourceFile | undefined>();
  const fileExistsCache = new Map<string, boolean>();
  const directoryExistsCache = new Map<string, boolean>();
  const realpathCache = new Map<string, string>();
  const baseDirectoryExists = baseHost.directoryExists?.bind(baseHost);
  const baseRealpath = baseHost.realpath?.bind(baseHost);

  cachedHost = {
    ...baseHost,
    fileExists(fileName: string): boolean {
      let exists = fileExistsCache.get(fileName);
      if (exists === undefined) {
        exists = baseHost.fileExists(fileName);
        fileExistsCache.set(fileName, exists);
      }
      return exists;
    },
    ...(baseDirectoryExists
      ? {
          directoryExists(directoryName: string): boolean {
            let exists = directoryExistsCache.get(directoryName);
            if (exists === undefined) {
              exists = baseDirectoryExists(directoryName);
              directoryExistsCache.set(directoryName, exists);
            }
            return exists;
          },
        }
      : {}),
    ...(baseRealpath
      ? {
          realpath(path: string): string {
            let resolved = realpathCache.get(path);
            if (resolved === undefined) {
              resolved = baseRealpath(path);
              realpathCache.set(path, resolved);
            }
            return resolved;
          },
        }
      : {}),
    getSourceFile(
      fileName: string,
      languageVersionOrOptions: ts.ScriptTarget | ts.CreateSourceFileOptions,
      onError?: (message: string) => void,
      shouldCreateNewSourceFile?: boolean,
    ): ts.SourceFile | undefined {
      if (!shouldCreateNewSourceFile && sourceFiles.has(fileName)) {
        return sourceFiles.get(fileName);
      }
      const sourceFile = baseHost.getSourceFile(fileName, languageVersionOrOptions, onError, shouldCreateNewSourceFile);
      if (!shouldCreateNewSourceFile) sourceFiles.set(fileName, sourceFile);
      return sourceFile;
    },
  };
  return cachedHost;
}

// ============================================================
// Public API
// ============================================================

/**
 * Converts a named TypeScript type to JSON Schema.
 *
 * @param filePath Absolute path to the TypeScript source file
 * @param typeName Name of the exported type alias or interface
 * @return JSON Schema representation of the type
 *
 * @throws {Error} If the type is not found or cannot be resolved
 */
export function typeToJsonSchema(filePath: string, typeName: string): JsonSchema {
  // On Windows, URL.pathname gives "/C:/..." - strip the leading slash for TypeScript
  const normalizedPath = filePath.replace(/^\/([A-Za-z]:)/, "$1");
  const cacheKey = `${normalizedPath}\0${typeName}`;
  const cached = schemaCache.get(cacheKey);
  if (cached !== undefined) return cached;

  const diskCachePath = getDiskCachePath(normalizedPath, typeName);
  const diskCached = readDiskCache(diskCachePath);
  if (diskCached !== undefined) {
    schemaCache.set(cacheKey, diskCached);
    return diskCached;
  }

  const tsProgram = ts.createProgram([normalizedPath], compilerOptions, getCompilerHost(), lastProgram);
  lastProgram = tsProgram;
  const schemaGen = createGenerator({ ...generatorConfig, tsProgram });
  const rawTypeSchema = schemaGen.createSchema(typeName);
  const normalized = normalizeSchema(rawTypeSchema as Record<string, unknown>);
  schemaCache.set(cacheKey, normalized);
  writeDiskCache(diskCachePath, tsProgram, normalized);
  return normalized;
}

// ============================================================
// Schema Normalization
// ============================================================

/**
 * Unwraps the top-level `$ref` produced by ts-json-schema-generator.
 *
 * The generator outputs `{ "$ref": "#/definitions/TypeName", "definitions": { ... } }`.
 * This function inlines the root definition so the schema directly describes the type.
 */
function normalizeSchema(raw: Record<string, unknown>): JsonSchema {
  const defs = raw.definitions as Record<string, JsonSchema> | undefined;

  if (typeof raw.$ref === "string" && defs) {
    const refName = extractRefName(raw.$ref);
    if (refName) {
      const definition = defs[refName];
      if (definition) {
        const { [refName]: _, ...remainingDefs } = defs;
        const result: JsonSchema = { ...definition };
        if (Object.keys(remainingDefs).length > 0) {
          result.definitions = remainingDefs;
        }
        return result;
      }
    }
  }

  const { definitions: _, ...rest } = raw;
  return { ...rest, ...(defs ? { definitions: defs } : {}) };
}

/** Extracts type name from a `#/definitions/` ref string. */
function extractRefName(ref: string): string | null {
  const prefix = "#/definitions/";
  if (ref.startsWith(prefix)) {
    return decodeURIComponent(ref.slice(prefix.length));
  }
  return null;
}

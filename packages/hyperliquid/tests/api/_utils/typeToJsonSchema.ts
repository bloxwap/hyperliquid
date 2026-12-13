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

  const tsProgram = ts.createProgram([normalizedPath], compilerOptions, getCompilerHost(), lastProgram);
  lastProgram = tsProgram;
  const schemaGen = createGenerator({ ...generatorConfig, tsProgram });
  const rawTypeSchema = schemaGen.createSchema(typeName);
  const normalized = normalizeSchema(rawTypeSchema as Record<string, unknown>);
  schemaCache.set(cacheKey, normalized);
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

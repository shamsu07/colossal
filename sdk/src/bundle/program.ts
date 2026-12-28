// How a program is bundled with the packages that it imports into one script for the engine.
import { readFile } from "node:fs/promises";
import { builtinModules, createRequire } from "node:module";
import { join } from "node:path";
import type { BuildOptions, Plugin } from "esbuild";

import { loaderOf } from "./missing.ts";

const nodeModules = new RegExp(`^(node:.*|${builtinModules.join("|")})$`);

/**
 * Takes the imports whose names match from what is in the engine already. `warningOf` may say something of
 * such a name in the file that imports it.
 */
export const inEngine = (
  filter: RegExp,
  warningOf?: (name: string, importer: string) => string | undefined,
): Plugin => ({
  name: "in-engine",
  setup(build) {
    const namespace = String(filter);
    build.onResolve({ filter }, ({ path, importer }) => {
      const text = warningOf?.(path, importer);
      return { path, namespace, warnings: text === undefined ? [] : [{ text }] };
    });
    build.onLoad({ filter: /.*/, namespace }, ({ path }) => ({
      contents: `module.exports = process.getBuiltinModule(${JSON.stringify(path)});`,
    }));
  },
});

/** Many SDKs call through axios, which offers its build on top of `fetch` only to browsers. */
const axiosOnFetch: Plugin = {
  name: "axios-on-fetch",
  setup(build) {
    build.onResolve({ filter: /^axios$/ }, ({ resolveDir }) => {
      const manifest = createRequire(join(resolveDir, "/")).resolve("axios/package.json");
      return { path: join(manifest, "../dist/esm/axios.js") };
    });
  },
};

/** Puts other addresses into all files, wherever they have these. */
export const instead = (addresses: Record<string, string>): Plugin => ({
  name: "instead",
  setup(build) {
    build.onLoad({ filter: /\.[cm]?[jt]sx?$/ }, async ({ path }) => {
      const before = await readFile(path, "utf8");
      const contents = Object.entries(addresses).reduce((text, [from, to]) => text.replaceAll(from, to), before);
      return contents === before ? undefined : { contents, loader: loaderOf(path) };
    });
  },
});

/** What every script for the engine has in common. */
export const script = {
  bundle: true,
  format: "iife",
  platform: "neutral",
  target: "es2023",
  mainFields: ["module", "main"],
  minify: true,
  // Error messages of a program name its functions.
  keepNames: true,
  legalComments: "none",
} satisfies BuildOptions;

/** The library is a part of each program, so an agent's folder needs none of its own. */
export const library: Plugin = {
  name: "library",
  setup(build) {
    build.onResolve({ filter: /^colossal$/ }, () =>
      build.resolve("../index", { resolveDir: import.meta.dirname, kind: "import-statement" }),
    );
  },
};

/**
 * How a program is bundled. The plugin comes first and says what `colossal` is. Packages often have a build
 * for places like this one, without files and processes.
 */
export const program = (colossal: Plugin, warningOf?: (name: string, importer: string) => string | undefined) =>
  ({
    ...script,
    conditions: ["workerd", "worker", "edge-light"],
    define: { "import.meta.url": '"file:///agent.js"', "process.env.NODE_ENV": '"production"' },
    plugins: [colossal, inEngine(nodeModules, warningOf), axiosOnFetch],
  }) satisfies BuildOptions;

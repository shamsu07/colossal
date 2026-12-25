// Bundles the adapter, or a program with the packages it imports, into one script for the engine.
import { builtinModules } from "node:module";
import { build } from "esbuild";

const options = {
  bundle: true,
  format: "iife",
  platform: "neutral",
  target: "es2023",
  mainFields: ["module", "main"],
  minify: true,
  // Error messages of a program name its functions.
  keepNames: true,
  legalComments: "none",
  logLevel: "error",
};

const builtins = new RegExp(`^(colossal|node:.*|${builtinModules.join("|")})$`);

/// Node's modules are in the adapter already.
const useBuiltins = {
  name: "builtins",
  setup(bundler) {
    bundler.onResolve({ filter: builtins }, ({ path }) => ({ path, namespace: "builtin" }));
    bundler.onLoad({ filter: /.*/, namespace: "builtin" }, ({ path }) => ({
      contents: `module.exports = process.getBuiltinModule(${JSON.stringify(path)});`,
    }));
  },
};

export const bundleAdapter = (outfile) =>
  build({ ...options, entryPoints: [new URL("adapter/index.js", import.meta.url).pathname], outfile });

/// Packages often have a build for places like this one, without files and processes.
export const bundleProgram = (entry, outfile) =>
  build({
    ...options,
    entryPoints: [entry],
    outfile,
    conditions: ["workerd", "worker", "edge-light"],
    define: { "import.meta.url": '"file:///agent.js"', "process.env.NODE_ENV": '"production"' },
    plugins: [useBuiltins],
  });

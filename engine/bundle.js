// Bundles the adapter, or one of the rig's programs, into one script for the engine.
import { build } from "esbuild";
import { inEngine, program, script } from "../sdk/src/bundle/program.ts";

export const bundleAdapter = (outfile) =>
  build({
    ...script,
    entryPoints: [new URL("adapter/index.js", import.meta.url).pathname],
    outfile,
    logLevel: "error",
  });

/// Here `colossal` is what the engine itself has, without the library.
export const bundleProgram = (entry, outfile) =>
  build({ ...program(inEngine(/^colossal$/)), entryPoints: [entry], outfile, logLevel: "error" });

// Bundles the adapter, or one of the rig's programs, into one script for the engine.
import { build } from "esbuild";
import { inEngine, library, program, script } from "../sdk/src/bundle/program.ts";

export const bundleAdapter = (outfile) =>
  build({
    ...script,
    entryPoints: [new URL("adapter/index.js", import.meta.url).pathname],
    outfile,
    logLevel: "error",
  });

/// For a program without our library, `colossal` is what the engine itself has.
export const builtin = inEngine(/^colossal$/);
export { library };

export const bundleProgram = (entry, outfile, colossal) =>
  build({ ...program(colossal), entryPoints: [entry], outfile, logLevel: "error" });

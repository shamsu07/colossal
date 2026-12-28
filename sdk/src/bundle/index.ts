// Makes one script of an agent's file and all that it imports, and sees that the script loads.
import { randomFillSync } from "node:crypto";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { type BuildFailure, build, formatMessages, type PartialMessage } from "esbuild";

import { Program } from "../engine.ts";
import { missingIn, warningOfModule, withInstall } from "./missing.ts";
import { inAuthorsFiles } from "./places.ts";
import { instead, library, program } from "./program.ts";
import { toolsIn } from "./tools.ts";

export { inAuthorsFiles } from "./places.ts";

/** An agent, ready to be handed to Colossal. */
export interface Bundle {
  /** The script. */
  text: string;
  /** Says which place in the script comes from which in the author's files. `inAuthorsFiles` reads it. */
  map: string;
  /** What can't work inside of Colossal, as far as it can be seen. */
  warnings: string[];
  /** How many bytes of memory the agent takes before its first turn. 256 MB are the most. */
  start: number;
  /** The files that it was made of. If one changes, the agent does. */
  files: string[];
  /** The tools that the author's own files name, as far as it can be seen. */
  tools: string[];
}

export interface Options {
  /** Addresses, and those to call in their place. */
  instead?: Record<string, string>;
}

/** The agent can't be made of these files. The message is for its author, with the lines in their files. */
export class BundleError extends Error {
  override name = "BundleError";
}

/** The most that a program may take before its first turn. */
const MOST_START = 256 * 2 ** 20;

export async function bundle(entry: string, options: Options = {}): Promise<Bundle> {
  const how = program(library, warningOfModule);
  const { outputFiles, warnings, metafile } = await build({
    ...how,
    plugins: [...how.plugins, instead(options.instead ?? {})],
    entryPoints: [entry],
    outfile: "agent.js",
    write: false,
    metafile: true,
    sourcemap: "external",
    sourcesContent: false,
    logLevel: "silent",
  }).catch(async (error: BuildFailure) => {
    throw error.errors ? new BundleError((await inWords(error.errors.map(withInstall), "error")).join("\n")) : error;
  });
  const [map, text] = [".js.map", ".js"].map(
    (end) => outputFiles.find(({ path }) => path.endsWith(end))?.text ?? "",
  ) as [string, string];
  const start = await load(text, map);
  if (start > MOST_START) {
    throw new BundleError(`The agent takes ${start >> 20} MB before its first turn, and 256 MB are the most.`);
  }
  // What comes from the engine is no file.
  const files = Object.keys(metafile.inputs).filter((path) => existsSync(path));
  const [missing, tools] = await Promise.all([missingIn(files), toolsIn(files)]);
  return { text, map, warnings: await inWords([...warnings, ...missing], "warning"), start, files, tools };
}

const inWords = (messages: PartialMessage[], kind: "error" | "warning") =>
  formatMessages(
    messages.map((message) => ({ ...message, pluginName: "" })),
    { kind },
  );

/** Loads the script as Colossal does, and returns how much memory it takes. */
async function load(text: string, map: string): Promise<number> {
  const logged: string[] = [];
  const outside = {
    time: 0,
    random: (bytes: Uint8Array) => void randomFillSync(bytes),
    read: () => undefined,
    log: (line: string) => void logged.push(line),
  };
  const engine = await WebAssembly.compile(await readFile(engineFile("engine.wasm")));
  try {
    const program = await Program.load(engine, [await readFile(engineFile("adapter.js"), "utf8"), text], outside);
    const { length } = program.memory;
    // The end of a wait that nobody waits for, which runs nothing of the author's.
    const turn = { number: 1, agent: "", values: {}, lists: {}, complete: true, waits: [] };
    const outcome = JSON.parse(program.step(JSON.stringify({ left: {}, turn, timer: { tag: 0 } })));
    if (outcome.status === "failed") throw new Error(outcome.reason);
    return length;
  } catch (error) {
    const said = [...logged, error instanceof Error ? error.message : String(error)].join("\n");
    throw new BundleError(`The agent doesn't load: ${inAuthorsFiles(said, map).trimEnd()}`);
  }
}

/** The engine comes along with the package. In the repository it is where its build leaves it. */
function engineFile(name: string): string {
  const places = [`../engine/${name}`, `../../../engine/target/${name}`];
  const files = places.map((place) => fileURLToPath(new URL(place, import.meta.url)));
  const file = files.find((file) => existsSync(file));
  if (!file) throw new Error(`there is no ${name}. Build the engine first, as engine/README.md says.`);
  return file;
}

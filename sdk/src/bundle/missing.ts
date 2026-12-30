// What an author's own files use and an agent hasn't got. Packages are left alone: most of them only look
// whether something is there, and go another way.
import { readFile } from "node:fs/promises";
import { SourceMap } from "node:module";
import { extname } from "node:path";
import { type Loader, type PartialMessage, transform } from "esbuild";

/** Node's modules that are there as far as agents need them. Of the others next to nothing is. */
const present = /^(node:)?(async_hooks|crypto|events|path|process|timers|url)$/;

/** What browsers and Node have for all programs, and what an agent does instead. */
const absent = {
  Intl: "Dates and numbers come out in one format here.",
  WebAssembly: "Put the module behind a tool.",
  WebSocket: "Use fetch. Its answers come whole.",
  Worker: "Make a helper.",
  XMLHttpRequest: "Use fetch.",
};

const isOwn = (path: string) => !/(^|[\\/])node_modules[\\/]/.test(path);

/** Whether the author wrote this file, and it has code. */
export const isOwnScript = (path: string) => isOwn(path) && /\.[cm]?[jt]sx?$/.test(path);

export const loaderOf = (path: string) => extname(path).replace(/[cm]/, "").slice(1) as Loader;

/** What an author should know of a module of Node that a file imports. */
export function warningOfModule(name: string, importer: string): string | undefined {
  if (!isOwn(importer) || present.test(name)) return undefined;
  return `An agent has next to nothing of "${name}", since it runs without files, processes and sockets.`;
}

/** Says how to get a package that isn't there. esbuild would leave it out, and then no agent could load. */
export function withInstall(error: PartialMessage): PartialMessage {
  const [, name] = /^Could not resolve "((?:@[\w.-]+\/)?\w[\w.-]*)(?:\/[^"]*)?"$/.exec(error.text ?? "") ?? [];
  // If a package is there and lacks only this file, more is said of it.
  const isMissing = error.notes?.length === 1 && error.notes[0]?.text?.startsWith("You can mark the path");
  return name && isMissing ? { ...error, notes: [{ text: `\`npm install ${name}\` gets it.` }] } : error;
}

const marks = Object.fromEntries(Object.keys(absent).map((name) => [name, `colossal_absent_${name}`]));

/** Warns where these files, if they are the author's own, use a global that isn't there, or a format of dates. */
export async function missingIn(files: string[]): Promise<PartialMessage[]> {
  return (await Promise.all(files.filter(isOwnScript).map(missingInOne))).flat();
}

/** What a file does, without its comments and types. A mark stands for a name that only its surroundings have. */
export async function codeOf(file: string): Promise<{ source: string; code: string; map: string }> {
  const source = await readFile(file, "utf8");
  const { code, map } = await transform(source, {
    loader: loaderOf(file),
    define: marks,
    sourcemap: "external",
    sourcefile: file,
    logLevel: "silent",
  });
  return { source, code, map };
}

async function missingInOne(file: string): Promise<PartialMessage[]> {
  const { source, code, map } = await codeOf(file);
  const places = new SourceMap(JSON.parse(map));
  const warnings: PartialMessage[] = [];
  for (const [index, line] of code.split("\n").entries()) {
    for (const use of line.matchAll(/\bcolossal_absent_(\w+)|\.(toLocale(?:Date|Time)?String)\(/g)) {
      const [, name, method] = use;
      // To ask whether something is there is how to do without it.
      if (line.slice(0, use.index).endsWith("typeof ")) continue;
      const origin = places.findOrigin(index + 1, use.index + 1);
      if (!("fileName" in origin)) continue;
      const text = name
        ? `An agent has no ${name}. ${absent[name as keyof typeof absent]}`
        : `${method} takes no format. ${absent.Intl}`;
      const lineText = source.split("\n")[origin.lineNumber - 1] ?? "";
      const location = { file, line: origin.lineNumber, column: origin.columnNumber - 1, lineText };
      warnings.push({ text, location });
    }
  }
  return warnings;
}

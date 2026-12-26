#!/usr/bin/env node
// colossal-bundle: makes one script of an agent's file, or finds the author's lines for an error in one.
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { basename, dirname, join } from "node:path";
import { text } from "node:stream/consumers";
import { parseArgs } from "node:util";

import { BundleError, bundle, inAuthorsFiles } from "./index.ts";

const USAGE = `colossal-bundle FILE [--out FILE]
  Makes one script of an agent and all that it imports, dist/NAME.js, and dist/NAME.js.map beside it.
colossal-bundle --lines MAP
  Reads an error of a running agent, and writes it with the lines in your own files.`;

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: { out: { type: "string" }, lines: { type: "string" } },
});
const [entry, ...more] = positionals;

if (values.lines !== undefined && positionals.length === 0) {
  process.stdout.write(inAuthorsFiles(await text(process.stdin), await readFile(values.lines, "utf8")));
} else if (entry === undefined || more.length > 0) {
  console.error(USAGE);
  process.exitCode = 2;
} else {
  const out = values.out ?? join("dist", `${basename(entry).replace(/\.\w+$/, "")}.js`);
  await write(entry, out).catch((error) => {
    if (!(error instanceof BundleError)) throw error;
    console.error(error.message);
    process.exitCode = 1;
  });
}

async function write(entry: string, out: string) {
  const { text, map, warnings, start } = await bundle(entry);
  for (const warning of warnings) console.error(warning);
  await mkdir(dirname(out), { recursive: true });
  await writeFile(out, text);
  await writeFile(`${out}.map`, map);
  console.log(
    `${out}: ${Math.ceil(text.length / 1024)} KB, and ${(start / 2 ** 20).toFixed(1)} MB of memory at its start`,
  );
}

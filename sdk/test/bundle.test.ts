import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";
import { after, before, test } from "node:test";
import { stripVTControlCharacters } from "node:util";

import { BundleError, bundle, inAuthorsFiles } from "../src/bundle/index.ts";
import { worldOf } from "./world.ts";

let folder = "";
before(async () => {
  folder = await mkdtemp(join(tmpdir(), "colossal-bundle-"));
});
after(() => rm(folder, { recursive: true }));

/** Writes the files, and returns the path of the first. */
async function write(files: Record<string, string>): Promise<string> {
  for (const [name, text] of Object.entries(files)) await writeFile(join(folder, name), text);
  return join(folder, Object.keys(files)[0] ?? "");
}

async function failure(files: Record<string, string>): Promise<string> {
  const error = await bundle(await write(files)).then(
    () => undefined,
    (error) => error,
  );
  assert(error instanceof BundleError, `${error}`);
  return stripVTControlCharacters(error.message);
}

test("an agent in TypeScript becomes one script that runs", async () => {
  const entry = await write({
    "agent.ts":
      'import { agent } from "colossal";\nimport { twice } from "./twice.ts";\nexport default agent((n: number) => twice(n));',
    "twice.ts": "export const twice = (n: number): number => 2 * n;",
  });
  const { text, warnings, start } = await bundle(entry);
  assert.deepEqual(warnings, []);
  assert(start > 1 << 20 && start < 8 << 20, `${start}`);
  assert.equal((await (await worldOf(text)).message(21)).result, 42);
});

test("an agent can use the built-in module and none of the library", async () => {
  const entry = await write({ "bare.js": 'process.getBuiltinModule("colossal").agent(() => "bare");' });
  const { text } = await bundle(entry);
  assert(text.length < 200, text);
  assert.equal((await (await worldOf(text)).message("")).result, "bare");
});

test("errors name the author's file and line: of the syntax, while it loads, and when it runs", async () => {
  assert.match(await failure({ "syntax.ts": "const a = 1;\nconst b = ;" }), /syntax\.ts:2:10/);
  assert.match(await failure({ "import.ts": '\nimport "nothing-such";' }), /import\.ts:2:7/);
  const loading = await failure({
    "loading.ts": 'import "./part.ts";',
    "part.ts": 'type A = string;\nconsole.log("so far");\nthrow new Error("not today" as A);',
  });
  assert.match(loading, /^The agent doesn't load: so far\nError: not today\n +at .*part\.ts:3:/);

  const entry = await write({
    "running.ts":
      'import { agent } from "colossal";\n\ninterface Order { paid: Date }\n\nagent((order: Order) => {\n  return order.paid.getTime();\n});',
  });
  const { text, map } = await bundle(entry);
  const { reason } = await (await worldOf(text)).message({});
  assert.match(reason ?? "", /agent\.js:/);
  assert.match(inAuthorsFiles(reason ?? "", map), /^TypeError: .*\n +at .*running\.ts:6:/);
});

test("a package that isn't there comes with the command that gets it, and nothing else does", async () => {
  const missing = (name: string) => failure({ "missing-package.ts": `import "${name}";` });
  assert.match(await missing("nothing-such"), /`npm install nothing-such` gets it/);
  assert.match(await missing("@some/thing.js/deep/file"), /`npm install @some\/thing\.js` gets it/);
  const there = join(folder, "node_modules/there");
  await mkdir(there, { recursive: true });
  await writeFile(join(there, "package.json"), '{"exports": {".": "./index.js"}}');
  await writeFile(join(there, "index.js"), "");
  for (const name of ["./nothing.ts", "there/other", "a b"]) {
    const said = await missing(name);
    assert(said.includes(`Could not resolve "${name}"`) && !said.includes("npm install"), said);
  }
});

test("a script that never becomes an agent is an error", async () => {
  assert.match(await failure({ "none.ts": 'console.log("hello");' }), /the program never called agent\(\)/);
});

test("what an own file uses and an agent hasn't got is a warning, and what a package uses isn't", async () => {
  await mkdir(join(folder, "node_modules/dates"), { recursive: true });
  const entry = await write({
    "missing.ts": `import { agent } from "colossal";
import { readFileSync } from "node:fs";
import { spawn } from "child_process";
import { randomUUID } from "node:crypto";
import dates from "dates";
const Worker = () => "one of its own";
// new WebSocket("in a comment")
agent((date: string) => {
  if (typeof Intl === "undefined") return new Date(date).toLocaleDateString("de");
  return [new Intl.DateTimeFormat("de"), readFileSync, spawn, randomUUID, dates, Worker, "Intl.NumberFormat"];
});`,
    "node_modules/dates/index.js": 'import "node:fs";\nexport default () => new Intl.DateTimeFormat("de");',
  });
  const { warnings } = await bundle(entry);
  const told = warnings.map((warning) => stripVTControlCharacters(warning).replace(/\s+/g, " "));
  const expected = [
    /next to nothing of "node:fs".* \S*missing\.ts:2:/,
    /next to nothing of "child_process".* \S*missing\.ts:3:/,
    /toLocaleDateString takes no format.* \S*missing\.ts:9:/,
    /has no Intl.* \S*missing\.ts:10:14/,
  ];
  assert.equal(told.length, expected.length, told.join("\n"));
  for (const [index, warning] of expected.entries()) assert.match(told[index] ?? "", warning);
});

test("the command writes the script and its map, and finds the lines of an error", async () => {
  const entry = await write({
    "late.ts": 'import { agent } from "colossal";\nagent(() => {\n  throw new Error("late");\n});',
  });
  const out = join(folder, "out", "late.js");
  const command = (args: string[], input = "") =>
    new Promise<{ code: unknown; stdout: string; stderr: string }>((resolve) => {
      const cli = new URL("../src/bundle/cli.ts", import.meta.url).pathname;
      const child = execFile(process.execPath, [cli, ...args], (error, stdout, stderr) =>
        resolve({ code: error?.code ?? 0, stdout, stderr }),
      );
      child.stdin?.end(input);
    });
  const made = await command([entry, "--out", out]);
  assert.match(made.stdout, /late\.js: \d+ KB, and \d+\.\d MB of memory at its start/);
  const { reason } = await (await worldOf(await readFile(out, "utf8"))).message("");
  assert.match((await command(["--lines", `${out}.map`], reason)).stdout, /Error: late\n +at .*late\.ts:3:/);
  assert.equal((await command([await write({ "bad.ts": "}" })])).code, 1);
  assert.equal((await command([])).code, 2);
});

test("the bundler says which files an agent is made of and which tools they name", async () => {
  const entry = await write({
    "tools.ts": `import { agent, mcp } from "colossal";
import { customer } from "./crm.ts";
mcp("github"); // and not tool:nothing
export default agent(async (id: string) => [await customer(id), await fetch("tool:" + id)]);`,
    "crm.ts": `export const customer = (id: string) => fetch(\`tool:crm/customers/\${id}\`, { headers: { a: "tool:spare" } });`,
  });
  const { files, tools } = await bundle(entry);
  const own = files.filter((file) => file.includes("colossal-bundle-")).map((file) => basename(file));
  assert.deepEqual(own.sort(), ["crm.ts", "tools.ts"]);
  assert.deepEqual(tools, ["crm", "github", "spare"]);
});

test("an agent can call another address than its files say, and its lines stay the same", async () => {
  const files = {
    "far.ts": `import { agent } from "colossal";
const far = "https://api.example.com/v1";
agent(() => {
  throw new Error(far);
});`,
  };
  const { text, map } = await bundle(await write(files), { instead: { "https://api.example.com": "tool:near" } });
  const { reason } = await (await worldOf(text)).message("");
  assert.match(inAuthorsFiles(reason ?? "", map), /^Error: tool:near\/v1\n +at .*far\.ts:4:/);
  assert((await bundle(await write(files))).text.includes("https://api.example.com/v1"));
});

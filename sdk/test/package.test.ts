import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { build } from "esbuild";

const sdk = new URL("..", import.meta.url).pathname;

test("the package that npm makes has all that an author needs", async (t) => {
  const folder = mkdtempSync(join(tmpdir(), "colossal-package-"));
  t.after(() => rmSync(folder, { recursive: true }));
  const run = (command: string, args: string[], cwd = folder) =>
    execFileSync(command, args, { cwd, encoding: "utf8", stdio: "pipe" });

  run("npm", ["pack", "--pack-destination", folder], sdk);
  const installed = join(folder, "node_modules/colossal");
  mkdirSync(installed, { recursive: true });
  run("tar", ["-xzf", "colossal-0.0.0.tgz", "--strip-components", "1", "-C", installed]);
  for (const name of ["esbuild", "@types"])
    symlinkSync(join(sdk, "node_modules", name), join(folder, "node_modules", name));

  writeFileSync(join(folder, "package.json"), '{ "type": "module" }');
  writeFileSync(
    join(folder, "agent.ts"),
    'import { agent } from "colossal";\nexport default agent(async (name: string, { ask }) => name + (await ask<string>("why?")));',
  );
  assert.match(run(process.execPath, [join(installed, "dist/bundle/cli.js"), "agent.ts"]), /^dist\/agent\.js: /);

  writeFileSync(
    join(folder, "app.ts"),
    'import { connect } from "colossal/client";\nimport type anna from "./agent.ts";\n' +
      'export const reply: Promise<string> = connect({ address: "", key: "" }).agent<typeof anna>("anna").ask("hi");',
  );
  // Neither the client nor anything that it imports may need more than a browser has.
  await build({ absWorkingDir: folder, entryPoints: ["app.ts"], bundle: true, platform: "neutral", write: false });
  const compiler = join(sdk, "node_modules/typescript/bin/tsc");
  const options = ["--noEmit", "--strict", "--module", "nodenext", "--allowImportingTsExtensions", "--types", "node"];
  run(process.execPath, [compiler, ...options, "agent.ts", "app.ts"]);

  for (const name of ["quickjs-ng", "wasi-libc", "compiler-rt", "core-js", "web-streams-polyfill"])
    assert.match(readFileSync(join(installed, `dist/engine/licenses/${name}.txt`), "utf8"), /Copyright \(c\) 20/);
});

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

const sdk = new URL("..", import.meta.url).pathname;

test("the package that npm makes has all that an author needs", (t) => {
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
    'import { agent } from "colossal";\nagent(async (name: string, { ask }) => name + (await ask<string>("why?")));',
  );
  assert.match(run(process.execPath, [join(installed, "dist/bundle/cli.js"), "agent.ts"]), /^dist\/agent\.js: /);
  const compiler = join(sdk, "node_modules/typescript/bin/tsc");
  run(process.execPath, [compiler, "--noEmit", "--strict", "--module", "nodenext", "--types", "node", "agent.ts"]);
});

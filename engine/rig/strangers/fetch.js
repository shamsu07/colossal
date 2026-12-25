// Fetches the strangers' agents at the commits in sources.json into source/ directories, checks them, and
// applies the changes that they needed.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";

const here = import.meta.dirname;
const sources = JSON.parse(await readFile(join(here, "sources.json"), "utf8"));

for (const [name, { repository, commit, files }] of Object.entries(sources)) {
  const target = join(here, name, "source");
  await rm(target, { recursive: true, force: true });
  for (const [path, expected] of Object.entries(files)) {
    const response = await fetch(`https://raw.githubusercontent.com/${repository}/${commit}/${path}`);
    if (!response.ok) throw new Error(`${name}: ${path} answers ${response.status}`);
    const content = Buffer.from(await response.arrayBuffer());
    const found = createHash("sha256").update(content).digest("hex");
    if (found !== expected) throw new Error(`${name}: ${path} is ${found}`);
    await mkdir(dirname(join(target, path)), { recursive: true });
    await writeFile(join(target, path), content);
  }
  const changes = join(here, name, "changes.patch");
  if (existsSync(changes)) execFileSync("patch", ["-s", "-p1", "-d", target, "-i", changes]);
}

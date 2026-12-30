// Fetches the strangers' agents at the commits in sources.json into source/ directories, checks them, and
// applies the changes that they needed.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { setTimeout as pause } from "node:timers/promises";

const here = import.meta.dirname;
const sources = JSON.parse(await readFile(join(here, "sources.json"), "utf8"));

for (const [name, { repository, commit, files }] of Object.entries(sources)) {
  const target = join(here, name, "source");
  await rm(target, { recursive: true, force: true });
  for (const [path, expected] of Object.entries(files)) {
    const content = await get(`https://raw.githubusercontent.com/${repository}/${commit}/${path}`);
    const found = createHash("sha256").update(content).digest("hex");
    if (found !== expected) throw new Error(`${name}: ${path} is ${found}`);
    await mkdir(dirname(join(target, path)), { recursive: true });
    await writeFile(join(target, path), content);
  }
  const changes = join(here, name, "changes.patch");
  if (existsSync(changes)) execFileSync("patch", ["-s", "-p1", "-d", target, "-i", changes]);
}

/** Tries again 1, 2, 4 and 8 seconds later, while the network fails or the server has a bad moment. */
async function get(address, seconds = 1) {
  const { error, status, content } = await fetch(address)
    .then(async (response) => ({ status: response.status, content: await response.arrayBuffer() }))
    .catch((error) => ({ error }));
  if (status === 200) return Buffer.from(content);
  const isPassing = error || status === 429 || status >= 500;
  if (!isPassing || seconds > 8) throw error ?? new Error(`${address} answers ${status}`);
  await pause(seconds * 1000);
  return get(address, seconds * 2);
}

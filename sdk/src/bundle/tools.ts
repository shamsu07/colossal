// Which tools an author's own files name, so that one that is missing is known before an agent needs it.
import { codeOf, isOwnScript } from "./missing.ts";

/** They are in addresses and in the place of keys, and MCP servers in calls of `mcp`. */
const named = /\btool:([\w-]+)|\bmcp\(\s*["'`]([\w-]+)["'`]/g;

/** The names of tools in these files, as far as they aren't made up while the agent runs. */
export async function toolsIn(files: string[]): Promise<string[]> {
  const scripts = await Promise.all(files.filter(isOwnScript).map(codeOf));
  const names = scripts.flatMap(({ code }) => [...code.matchAll(named)].map(([, tool, server]) => tool ?? server));
  return [...new Set(names as string[])].sort();
}

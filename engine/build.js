// Bundles the adapter, its tests and the rig's agents into target/. Prints how large each became.
import { copyFile, mkdir, stat } from "node:fs/promises";
import { builtin, bundleAdapter, bundleProgram, library } from "./bundle.js";

const here = (path) => new URL(path, import.meta.url).pathname;

const outputs = {
  adapter: bundleAdapter(here("target/adapter.js")),
  library: bundleProgram(here("rig/agents/library.js"), here("target/library.js"), library),
};
const agents = ["ai-sdk", "anthropic", "langgraph", "openai", "budget"];
const strangers = ["deep-research", "react-agent", "research-bot", "book-flight", "researchpilot"];
const programs = {
  "adapter-tests": "adapter/test/index.js",
  ...Object.fromEntries(agents.map((name) => [name, `rig/agents/${name}.js`])),
  ...Object.fromEntries(strangers.map((name) => [name, `rig/strangers/${name}/agent.js`])),
};
for (const [name, entry] of Object.entries(programs)) {
  outputs[name] = bundleProgram(here(entry), here(`target/${name}.js`), builtin);
}
// Whose code is in the adapter.
await mkdir(here("target/licenses"), { recursive: true });
for (const name of ["core-js", "web-streams-polyfill"]) {
  await copyFile(here(`node_modules/${name}/LICENSE`), here(`target/licenses/${name}.txt`));
}
for (const [name, output] of Object.entries(outputs)) {
  await output;
  const { size } = await stat(here(`target/${name}.js`));
  console.log(`${name}: ${Math.round(size / 1024)} KiB`);
}

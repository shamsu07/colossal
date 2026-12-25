// Bundles the adapter, its tests and the rig's agents into target/. Prints how large each became.
import { stat } from "node:fs/promises";
import { bundleAdapter, bundleProgram } from "./bundle.js";

const here = (path) => new URL(path, import.meta.url).pathname;

const outputs = { adapter: bundleAdapter(here("target/adapter.js")) };
const agents = ["ai-sdk", "anthropic", "langgraph", "openai", "budget"];
const programs = {
  "adapter-tests": "adapter/test/index.js",
  ...Object.fromEntries(agents.map((name) => [name, `rig/agents/${name}.js`])),
};
for (const [name, entry] of Object.entries(programs)) {
  outputs[name] = bundleProgram(here(entry), here(`target/${name}.js`));
}
for (const [name, output] of Object.entries(outputs)) {
  await output;
  const { size } = await stat(here(`target/${name}.js`));
  console.log(`${name}: ${Math.round(size / 1024)} KiB`);
}

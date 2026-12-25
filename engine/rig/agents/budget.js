// An agent without a framework. It remembers what was left of its budget when it began, says so only in
// its last request, and stops early if it spends too fast.
import { agent } from "colossal";
import { z } from "zod";
import { tools } from "./tools.js";

const headers = { "x-api-key": "tool:anthropic", "anthropic-version": "2023-06-01" };
const offered = tools.map(({ name, description, schema }) => ({
  name,
  description,
  input_schema: z.toJSONSchema(schema),
}));

async function ask(messages, more) {
  const body = JSON.stringify({ model: "claude-sonnet-5-6", max_tokens: 4096, messages, ...more });
  for (;;) {
    const response = await fetch("https://api.anthropic.com/v1/messages", { method: "POST", headers, body }).catch(
      () => undefined,
    );
    if (response?.ok) return (await response.json()).content;
    await new Promise((resolve) => setTimeout(resolve, 1_000 + 1_000 * Math.random()));
  }
}

agent(async ({ question }, { limits }) => {
  const began = limits.left().cents;
  const messages = [{ role: "user", content: question }];
  while (limits.left().cents > began - 1_500) {
    const content = await ask(messages, { tools: offered });
    messages.push({ role: "assistant", content });
    const uses = content.filter(({ type }) => type === "tool_use");
    if (!uses.length) break;
    const results = uses.map(async ({ id, name, input }) => ({
      type: "tool_result",
      tool_use_id: id,
      content: await tools.find((tool) => tool.name === name).run(input),
    }));
    messages.push({ role: "user", content: await Promise.all(results) });
  }
  const [last] = await ask([...messages, { role: "user", content: `Sum up. We began with ${began} cents.` }]);
  return last.text;
});

import { Agent, OpenAIProvider, Runner, tool } from "@openai/agents";
import { agent } from "colossal";
import { tools } from "./tools.js";

const helper = new Agent({
  name: "helper",
  instructions: "Help.",
  model: "gpt-6.3",
  tools: tools.map(({ name, description, schema, run }) =>
    tool({ name, description, parameters: schema, execute: run }),
  ),
});
const runner = new Runner({ modelProvider: new OpenAIProvider({ apiKey: "tool:openai" }), tracingDisabled: true });

agent(async ({ question, stream }) => {
  const result = await runner.run(helper, question, { maxTurns: 100, stream });
  if (!stream) return result.finalOutput;
  let said = "";
  for await (const piece of result.toTextStream()) said += piece;
  await result.completed;
  return said;
});

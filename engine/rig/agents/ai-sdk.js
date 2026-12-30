import { createAnthropic } from "@ai-sdk/anthropic";
import { generateText, stepCountIs, streamText, tool } from "ai";
import { agent } from "colossal";
import { tools } from "./tools.js";

const anthropic = createAnthropic({ apiKey: "tool:anthropic" });

agent(async ({ question, stream }) => {
  const options = {
    model: anthropic("claude-sonnet-5-6"),
    prompt: question,
    stopWhen: stepCountIs(100),
    tools: Object.fromEntries(
      tools.map(({ name, description, schema, run }) => [
        name,
        tool({ description, inputSchema: schema, execute: run }),
      ]),
    ),
  };
  if (!stream) return (await generateText(options)).text;
  let said = "";
  for await (const piece of streamText(options).textStream) said += piece;
  return said;
});

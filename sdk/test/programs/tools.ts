import { createAnthropic } from "@ai-sdk/anthropic";
import { generateText, stepCountIs } from "ai";
import { agent, mcp } from "colossal";

mcp("github");
const model = createAnthropic({ apiKey: "tool:anthropic" })("claude-opus-5-6");

agent(async (prompt: string, { tools }) => {
  const { text } = await generateText({ model, tools, prompt, stopWhen: stepCountIs(5) });
  return text;
});

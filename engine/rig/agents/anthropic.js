import Anthropic from "@anthropic-ai/sdk";
import { betaZodTool } from "@anthropic-ai/sdk/helpers/beta/zod";
import { agent } from "colossal";
import { tools } from "./tools.js";

const client = new Anthropic({ apiKey: "tool:anthropic" });

agent(async ({ question, stream }) => {
  const options = {
    model: "claude-sonnet-5-6",
    max_tokens: 4096,
    messages: [{ role: "user", content: question }],
    tools: tools.map(({ name, description, schema, run }) =>
      betaZodTool({ name, description, inputSchema: schema, run }),
    ),
  };
  if (!stream) {
    const last = await client.beta.messages.toolRunner(options);
    return last.content.map((block) => block.text ?? "").join("");
  }
  let said = "";
  for await (const messages of client.beta.messages.toolRunner({ ...options, stream })) {
    for await (const event of messages) said += event.delta?.text ?? "";
  }
  return said;
});

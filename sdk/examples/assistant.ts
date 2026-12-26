import { createAnthropic } from "@ai-sdk/anthropic";
import { generateText, stepCountIs } from "ai";
import { agent } from "colossal";

const anthropic = createAnthropic({ apiKey: "tool:anthropic" }); // the name of a tool, never a key

export default agent(async (message, { state, tools }) => {
  const talk = state.list("talk");
  talk.append({ role: "user", content: message });
  const result = await generateText({
    model: anthropic("claude-opus-5-6"),
    tools,
    messages: talk.all(),
    stopWhen: stepCountIs(50),
  });
  talk.append(...result.response.messages);
  return result.text;
});

// Keeps a talk going. It asks its model for a stream, so that people see the words while they come.
import { createAnthropic } from "@ai-sdk/anthropic";
import { streamText } from "ai";
import { agent } from "colossal";

const anthropic = createAnthropic({ apiKey: "tool:anthropic" });

export default agent(async (message: string, { state }) => {
  const talk = state.list("talk");
  talk.append({ role: "user", content: message });
  const result = streamText({
    model: anthropic("claude-sonnet-5-6"),
    messages: talk.all(),
    // A call goes out only if the money for its longest answer is there.
    maxOutputTokens: 4_000,
  });
  // Otherwise the SDK says only that there is no text, and not why.
  for await (const part of result.fullStream) if (part.type === "error") throw part.error;
  talk.append(...(await result.response).messages);
  return result.text;
});

// On our library and the AI SDK. It keeps the talk in named state, and starts things that outlive the turn.
import { createAnthropic } from "@ai-sdk/anthropic";
import { generateText, stepCountIs, tool } from "ai";
import { agent } from "colossal";
import { tools } from "./tools.js";

const anthropic = createAnthropic({ apiKey: "tool:anthropic" });

agent(async ({ question }, { state, later, sleep, left, signal }) => {
  const talk = state.list("talk");
  talk.append({ role: "user", content: question });
  later.wake("tomorrow", "1 day");
  later.wake("never", "2 hours");
  later.fetch("note", "https://notes.example/later");
  const { text, response } = await generateText({
    model: anthropic("claude-sonnet-5-6"),
    messages: talk.all(),
    tools: Object.fromEntries(
      tools.map(({ name, description, schema, run }) => [
        name,
        tool({ description, inputSchema: schema, execute: run }),
      ]),
    ),
    stopWhen: stepCountIs(100),
    abortSignal: signal,
  });
  await sleep("1 minute");
  later.cancel("never");
  talk.append(...response.messages);
  return `${text} ${left().time}`;
});

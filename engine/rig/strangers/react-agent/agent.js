import "./keys.js";
import { agent } from "colossal";
import { agent as assistant } from "./source/src/agent.ts";

agent(async ({ question }) => {
  const { messages } = await assistant.invoke({ messages: [{ role: "user", content: question }] });
  return messages.at(-1).content;
});

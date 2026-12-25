import { ChatAnthropic } from "@langchain/anthropic";
import { ToolMessage } from "@langchain/core/messages";
import { tool } from "@langchain/core/tools";
import { Annotation, END, MessagesAnnotation, START, Send, StateGraph, getConfig } from "@langchain/langgraph";
import { agent } from "colossal";
import { tools } from "./tools.js";

const known = Object.fromEntries(
  tools.map(({ name, description, schema, run }) => [name, tool(run, { name, description, schema })]),
);
const model = new ChatAnthropic({ model: "claude-sonnet-5-6", apiKey: "tool:anthropic" }).bindTools(
  Object.values(known),
);

const State = Annotation.Root({
  ...MessagesAnnotation.spec,
  ran: Annotation({ reducer: (left, right) => left + right, default: () => 0 }),
});

// Each tool runs in a branch of the graph, and finds its configuration through AsyncLocalStorage.
const graph = new StateGraph(State)
  .addNode("think", async ({ messages }) => ({ messages: [await model.invoke(messages)] }))
  .addNode("act", async ({ id, name, args }) => {
    const found = await known[name].invoke(args);
    const { thread } = getConfig().configurable;
    return { messages: [new ToolMessage({ tool_call_id: id, content: `${thread}: ${found}` })], ran: 1 };
  })
  .addEdge(START, "think")
  .addConditionalEdges("think", ({ messages }) => {
    const calls = messages.at(-1).tool_calls ?? [];
    return calls.length ? calls.map((call) => new Send("act", call)) : END;
  })
  .addEdge("act", "think")
  .compile();

agent(async ({ question, stream }) => {
  const input = { messages: [{ role: "user", content: question }] };
  const config = { recursionLimit: 200, configurable: { thread: "one" } };
  if (!stream) {
    const { messages, ran } = await graph.invoke(input, config);
    return `${ran} tools: ${messages.at(-1).text}`;
  }
  let said = "";
  for await (const [message] of await graph.stream(input, { ...config, streamMode: "messages" })) {
    said += message.text;
  }
  return said;
});

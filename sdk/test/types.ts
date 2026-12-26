// What must not compile. `tsc` checks this file, and nothing runs it: each line below a mark has to be an error.
import { generateText, type LanguageModel } from "ai";
import { agent, mcp, reasonOf, type Tools } from "colossal";

declare const model: LanguageModel;

agent(async (message, { state, helpers, later, ask, sleep, receive, left, send, from }) => {
  // @ts-expect-error: nobody knows what a message is before it is looked at
  message.text;
  // @ts-expect-error: this is no time
  await sleep("3 dayz");
  // @ts-expect-error: a time needs its unit
  await ask("may I?", "3");
  await sleep("1.5 hours");

  // @ts-expect-error: a value may be missing
  state.get<{ name: string }>("customer").name;
  // @ts-expect-error: what is asked for is what is kept
  state.list<number>("numbers").append("one");

  // @ts-expect-error: a helper has a name
  helpers.make({ find: "a" });
  // @ts-expect-error: a caller outside has no id to write to
  send(from.agent, "hello");
  // @ts-expect-error: what later starts has a name, since its end comes in another turn
  later.wake("1 day");
  // @ts-expect-error: nothing comes back in this turn
  (await later.ask("refund", "may I?")).yes;

  const received = await receive();
  // @ts-expect-error: a helper may have failed instead
  received.message;
  // @ts-expect-error: it is a function, since each look is saved with the step
  left.money;

  // @ts-expect-error: a call goes out once, keyed or repeated
  await fetch("tool:bank/pay", { colossal: { sending: "twice" } });
  // @ts-expect-error: there is no such reason
  if (reasonOf(message) === "noMony") return;

  // The AI SDK takes the tools as they are.
  const tools: Tools = await mcp("github");
  await generateText({ model, tools, prompt: "hello" });
  // @ts-expect-error: a server is found by its name
  await mcp(new URL("https://mcp.example"));
});

agent(
  (message: { question: string }) => message.question,
  (event) => {
    // @ts-expect-error: only an answer has a response
    event.response;
    // @ts-expect-error: there is no such event
    if (event.kind === "answered") return;
  },
);

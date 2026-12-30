// What must not compile. `tsc` checks this file, and nothing runs it: each line below a mark has to be an error.
import { generateText, type LanguageModel } from "ai";
import { agent, mcp, reasonOf, type Tools } from "colossal";
import { connect } from "colossal/client";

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

const orders = agent(async (message: { order: number }, { state }) => {
  if (message.order < 0) return null;
  return { sent: new Date(message.order), items: state.list<string>("items").all() };
});
const silent = agent((_: string) => {});

const colossal = connect({ address: "https://colossal.example", key: "" });
// @ts-expect-error: the key and the address have names, so that nobody mixes them up
connect("https://colossal.example", "");
// @ts-expect-error: a string is no agent's type
colossal.agent<string>("anna");

const anna = colossal.agent<typeof orders>("anna", { program: "orders" });
// @ts-expect-error: the agent wants an order
await anna.send("17");
// @ts-expect-error: the order is a number
anna.stream({ order: "17" });
const reply = await anna.ask({ order: 17 });
// @ts-expect-error: the agent may return null
reply.items;
// @ts-expect-error: a date is a string when it arrives
reply?.sent.getTime();
const items: string[] | undefined = reply?.items;
for await (const part of anna.stream({ order: 17 })) {
  // @ts-expect-error: only some parts have a text
  part.text;
  if (part.kind === "reply") part.reply satisfies typeof reply;
}

const nothing: null = await colossal.agent<typeof silent>("ben").ask("hi");
// @ts-expect-error: nobody knows what comes back without the agent's type
(await colossal.agent("carl").ask(items ?? nothing)).items;
// @ts-expect-error: a value may be missing
(await anna.value<string>("color")).length;
for await (const need of colossal.stuck()) {
  // @ts-expect-error: only a call has a request to agree to
  await colossal.agree(need);
  if (need.needs === "decide") await colossal.agree(need);
}

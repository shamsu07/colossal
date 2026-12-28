// An app keeps on talking to agents while machines, doors, workers and gateways are killed and frozen.
import assert from "node:assert/strict";
import { after, before, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import type { MessageOf, ReplyOf } from "../../src/client/agent.ts";
import { connect, type RemoteAgent } from "../../src/client.ts";
import type program from "./agent.ts";
import { address, furnish, key, provider, WORDS } from "./cluster.ts";

type Program = typeof program;
type Anna = RemoteAgent<MessageOf<Program>, ReplyOf<Program>>;

const seconds = Number(process.env.COLOSSAL_SECONDS ?? 15);
const { url, close } = await provider();
after(close);
before(() => furnish(url));

/** How long anything may take, whatever dies meanwhile. */
const patience = () => ({ signal: AbortSignal.timeout(50_000) });
const count = { sent: 0, words: 0, missed: 0, again: 0 };
const { fetch } = globalThis;
globalThis.fetch = (...request) => {
  count.sent += 1;
  return fetch(...request);
};

/** Does this as often as there is time for it, and then sees that the agent heard all of it once. */
async function talk(name: string, turn: (anna: Anna, what: string) => Promise<void>) {
  // Each goes to another machine first.
  const start = name.length % address.length;
  const colossal = connect({ address: [...address.slice(start), ...address.slice(0, start)], key });
  const anna = colossal.agent<Program>(name, { program: "test" });
  const told: string[] = [];
  while (performance.now() < seconds * 1_000) {
    told.push(`${told.length}`);
    await turn(anna, `${told.length - 1}`);
  }
  const heard: string[] = [];
  for await (const what of anna.list<string>("heard", patience())) heard.push(what);
  assert.deepEqual(heard, told);
  assert.equal((await anna.look(patience())).turn, told.length);
  return told.length;
}

async function say(anna: Anna, what: string) {
  assert.equal(await anna.ask({ do: "say", what }, patience()), `you said: ${what}`);
  await anna.hold(patience());
  await anna.resume(patience());
}

async function listen(anna: Anna, what: string) {
  // Where the next word is, unless nobody knows.
  let place: number | undefined = 0;
  let reply: unknown;
  for await (const part of anna.stream({ do: "think", what }, patience())) {
    switch (part.kind) {
      case "text":
        assert.ok(place === undefined || WORDS.startsWith(part.text, place), `${part.text} comes at ${place}`);
        place = WORDS.indexOf(part.text) + part.text.length;
        count.words += part.text.length;
        break;
      case "again":
        place = 0;
        count.again += 1;
        break;
      case "missed":
        place = undefined;
        count.missed += 1;
        break;
      default:
        reply = "reply" in part ? part.reply : assert.fail(part.kind);
    }
  }
  assert.equal(reply, WORDS);
}

async function answer(anna: Anna, what: string) {
  const id = await anna.send({ do: "ask", what }, patience());
  const colossal = connect({ address, key });
  for (;;) {
    const [wait] = (await anna.look(patience())).waits;
    if (wait?.for !== "answer") {
      await sleep(20);
      continue;
    }
    assert.deepEqual(wait.text, { title: what });
    await colossal.answer(wait.question, { yes: what }, patience());
    break;
  }
  assert.deepEqual(await anna.reply(id, patience()), { answer: { yes: what } });
}

test("every message is answered once, whatever dies", async () => {
  const names = (count: number, name: string) => Array.from({ length: count }, (_, index) => name + "i".repeat(index));
  const told = await Promise.all([
    ...names(8, "talker").map((name) => talk(name, say)),
    ...names(6, "listener").map((name) => talk(name, listen)),
    ...names(4, "person").map((name) => talk(name, answer)),
  ]);
  const messages = told.reduce((sum, count) => sum + count);
  assert.ok(told.every((count) => count > 0));
  console.log(`${messages} messages`, count);
});

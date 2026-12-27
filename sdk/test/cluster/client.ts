// All that an app does with agents, against a cluster of which nothing dies.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { after, before, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { build } from "esbuild";

import { type AgentDetail, ColossalError, connect, type Need, type RemoteAgent } from "../../src/client.ts";
import type program from "./agent.ts";
import { address, change, furnish, key, provider, putProgram, WORDS } from "./cluster.ts";

const { url, close } = await provider();
after(close);
before(async () => {
  await furnish(url);
  await change("POST", "/v1/boundaries", { name: "shop" });
  await furnish(url, "shop");
  await putProgram("writer", "examples/writer.ts", url);
  await change("PUT", "/v1/tools/anthropic", { address: `${url}/`, sending: "repeat", price: { each: "0.01" } });
});

const colossal = connect({ address, key });
// Another machine, which hears of everything a little later.
const elsewhere = connect({ address: address.toReversed(), key });
const agentOf = (name: string, from = colossal) => from.agent<typeof program>(name, { program: "test" });

async function all<Item>(items: AsyncIterable<Item>): Promise<Item[]> {
  const found: Item[] = [];
  for await (const item of items) found.push(item);
  return found;
}

/** The first of these that is found. */
async function first<Found>(look: () => Promise<Found | undefined>): Promise<Found> {
  for (let turn = 0; turn < 1_000; turn += 1) {
    const found = await look();
    if (found !== undefined) return found;
    await sleep(20);
  }
  assert.fail("it never comes");
}

const codeOf = async (work: Promise<unknown>) => {
  const error = await work.then(
    () => assert.fail("it worked"),
    (error) => error,
  );
  assert.ok(error instanceof ColossalError, `${error}`);
  return error.code;
};

const waitOf = (agent: Pick<RemoteAgent, "look">) =>
  first(async (): Promise<AgentDetail["waits"][number] | undefined> => (await agent.look()).waits[0]);
const needOf = (name: string, place = colossal): Promise<Need> =>
  first(async () => (await all(place.stuck())).find(({ agent }) => agent === name));

test("an agent is made with its first message, and one sees what it keeps", async () => {
  const name = "anna/b @c?%2F🦏";
  assert.equal(await codeOf(colossal.agent(name).send("hi")), "no_agent");
  assert.equal(await codeOf(colossal.agent(name, { program: "none" }).send("hi")), "no_program");
  const anna = agentOf(name);
  assert.equal(await anna.ask({ do: "say", what: "hi" }), "you said: hi");
  const id = await anna.send({ do: "say", what: "there" });
  assert.equal(await agentOf(name, elsewhere).reply(id), "you said: there");

  for (const place of [colossal, elsewhere]) {
    const found = (await all(place.agents())).find((agent) => agent.name === name);
    assert.deepEqual([found?.program, found?.state, found?.turn], ["test", "idle", 2]);
  }
  assert.deepEqual(await anna.value("last"), { job: "say", what: "there" });
  assert.equal(await anna.value("first"), undefined);
  assert.deepEqual(
    (await all(anna.values())).map(({ name }) => name),
    ["last"],
  );
  assert.deepEqual(await all(anna.lists()), [{ name: "heard", length: 2 }]);
  assert.deepEqual(await all(anna.list("heard", { from: 1 })), ["there"]);
});

test("a message under an id that was used isn't heard again", async () => {
  const anna = agentOf("twice");
  const id = await anna.send({ do: "say", what: "once" });
  await agentOf("twice", elsewhere).send({ do: "say", what: "once" }, { id });
  assert.equal(await anna.ask({ do: "say", what: "once" }, { id }), "you said: once");
  assert.equal((await anna.look()).turn, 1);
  assert.equal(await codeOf(anna.send({ do: "say", what: "other" }, { id })), "request_reused");
});

test("a failed turn says why", async () => {
  const work = agentOf("ben").ask({ do: "fail", what: "no order 17" });
  await assert.rejects(work, { name: "ColossalError", code: "failed", why: "threw", message: /no order 17/ });
  assert.equal((await agentOf("ben").look()).last_failed?.why, "threw");
});

test("the model's words come before the reply", async () => {
  const parts = await all(agentOf("carl").stream({ do: "think", what: "" }));
  const words = parts.map((part) => (part.kind === "text" ? part.text : ""));
  assert.equal(words.join(""), WORDS);
  assert.ok(words.length > 3, "they came all at once");
  assert.deepEqual(parts.at(-1), { kind: "reply", reply: WORDS });
});

test("a person answers a question, long or short, with any value", async () => {
  const dora = agentOf("dora");
  for (const what of ["may I?", "why? ".repeat(2_000)]) {
    const id = await dora.send({ do: "ask", what });
    const wait = await waitOf(dora);
    assert.ok(wait.for === "answer");
    const need = await needOf("dora");
    assert.ok(need.needs === "answer" && need.question === wait.question);
    assert.equal(wait.cut, what.length > 4_000 ? true : undefined);
    assert.deepEqual((await elsewhere.question(wait.question)).text, { title: what });
    const answer = { yes: [1, "2", null] };
    await colossal.answer(wait.question, answer);
    assert.deepEqual(await dora.reply(id), { answer });
    assert.equal(await codeOf(colossal.answer(wait.question, "no")), "no_call");
  }
});

test("a person agrees to a call or refuses it", async () => {
  const shop = colossal.in("shop");
  const emil = shop.agent<typeof program>("emil", { program: "test" });
  for (const [decide, end] of [
    ["agree", "paid"],
    ["refuse", "refused"],
  ] as const) {
    const id = await emil.send({ do: "pay", what: "17 dollars" });
    const need = await needOf("emil");
    assert.ok(need.needs === "decide");
    assert.deepEqual([need.in, need.tool, need.method, need.body], ["shop", "bank", "POST", "17 dollars"]);
    assert.equal(await codeOf(colossal[decide]({ ...need, request: "0".repeat(64) })), "other_request");
    await colossal[decide](need);
    assert.equal(await emil.reply(id), end);
  }
  assert.equal(await codeOf(colossal.agent("emil").look()), "no_agent");
});

test("the helpers of an agent are found inside of it", async () => {
  const hanna = agentOf("hanna");
  assert.equal(await hanna.ask({ do: "make", what: "part" }), null);
  const inside = colossal.in("@hanna");
  const [helper] = await first(async () => {
    const helpers = await all(inside.agents());
    return helpers.some(({ turn, state }) => turn === 1 && state === "idle") ? helpers : undefined;
  });
  assert.equal(helper?.name, "helper");
  assert.deepEqual(await all(inside.agent("helper").list("heard")), ["part"]);
});

test("an agent is held, goes on, and ends", async () => {
  const fred = agentOf("fred");
  await fred.ask({ do: "say", what: "hi" });
  await fred.hold();
  assert.equal(await codeOf(fred.hold()), "held");
  const id = await fred.send({ do: "say", what: "still there?" });
  const { state, held, because, inbox } = await fred.look();
  assert.deepEqual([state, held, inbox], ["held", "by_person", 1]);
  assert.ok(because.length > 0);
  const need = await needOf("fred");
  assert.ok(need.needs === "resume" && need.held === "by_person");
  const signal = AbortSignal.timeout(300);
  await assert.rejects(fred.reply(id, { signal }), { name: "TimeoutError" });
  await fred.resume();
  assert.equal(await fred.reply(id), "you said: still there?");
  await fred.end();
  assert.equal(await codeOf(fred.look()), "no_agent");
});

test("whoever may only write hears no words", async () => {
  const added = (await change("POST", "/v1/people", { name: "writer", rights: ["write"] })) as { key: string };
  const gina = agentOf("gina", connect({ address, key: added.key }));
  assert.equal(await gina.ask({ do: "say", what: "hi" }), "you said: hi");
  assert.equal(await codeOf(all(gina.stream({ do: "think", what: "" }))), "denied");
});

test("the example app shows a browser the words while they come", async (t) => {
  const folder = await mkdtemp(join(tmpdir(), "colossal-app-"));
  t.after(() => rm(folder, { recursive: true }));
  const file = (path: string) => new URL(`../../${path}`, import.meta.url).pathname;
  const outfile = join(folder, "app.mjs");
  const alias = { "colossal/client": file("src/client.ts") };
  await build({
    entryPoints: [file("examples/app.ts")],
    alias,
    bundle: true,
    platform: "node",
    format: "esm",
    outfile,
  });
  const app = spawn(process.execPath, [outfile], {
    env: { ...process.env, PORT: "0" },
    stdio: ["ignore", "pipe", "inherit"],
  });
  t.after(() => app.kill());
  let port: string | undefined;
  for await (const line of createInterface(app.stdout)) {
    port = /port: (\d+)/.exec(line)?.[1];
    if (port) break;
  }
  const page = await (await fetch(`http://127.0.0.1:${port}/`)).text();
  assert.match(page, /<form>/);

  const say = async () => {
    const response = await fetch(`http://127.0.0.1:${port}/messages`, { method: "POST", body: "write" });
    const lines = (await response.text()).trim().split("\n");
    return lines.map((line) => JSON.parse(line));
  };
  for (const _ of ["the first message", "the second"]) {
    const shown = await say();
    assert.equal(shown.at(-1), WORDS);
    assert.ok(shown.length > 3, "they came all at once");
    for (const words of shown) assert.ok(WORDS.startsWith(words), words);
  }
  assert.equal((await all(colossal.agent("anna").list("talk"))).length, 4);
});

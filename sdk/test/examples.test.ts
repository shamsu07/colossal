import assert from "node:assert/strict";
import { test } from "node:test";

import { bundle } from "../src/bundle/index.ts";
import { inTurn, isModel, models, say, use } from "./model.ts";
import { type Answer, type World, worldOf } from "./world.ts";

const DAY = 86_400_000;

async function example(name: string): Promise<World> {
  const { text, warnings } = await bundle(new URL(`../examples/${name}.ts`, import.meta.url).pathname);
  assert.deepEqual(warnings, []);
  return worldOf(text);
}

test("the assistant of the design answers, and remembers the talk", async () => {
  const world = await example("assistant");
  world.answer = inTurn([[say("Hello!")], [say("You said hi.")]]);
  assert.equal((await world.message("hi")).result, "Hello!");
  assert.equal((await world.message("what did I say?")).result, "You said hi.");
  const [, second] = models(world);
  assert.deepEqual(
    second?.messages.map(({ role }) => role),
    ["user", "assistant", "user"],
  );
});

const payment = { order: "17", dollars: 840 };

async function supportAsked(person: () => Answer, paid: () => Answer) {
  const world = await example("support");
  const contents = [[use("a", "customer", { email: "a+b@c.de" })], [use("b", "refund", payment)], [say("Done.")]];
  world.answer = inTurn(contents, ({ url }) => (url.startsWith("tool:crm") ? { body: "order 17" } : paid()));
  world.person = person;
  const { result, reason } = await world.message("I want my money back");
  assert.equal(result, "Done.", reason);
  const told = models(world).at(-1)?.messages.at(-1)?.content[0]?.content;
  return { others: world.calls.filter((call) => !isModel(call)), told: JSON.stringify(told) };
}

test("support pays back once after a person's yes, days later", async () => {
  const { others, told } = await supportAsked(
    () => ({ after: 2 * DAY, body: "yes" }),
    () => ({ body: "ok" }),
  );
  assert.deepEqual(
    others.map(({ url, sending }) => [url, sending]),
    [
      ["tool:crm/customers?email=a%2Bb%40c.de", undefined],
      ["tool:payments/refunds", "once"],
    ],
  );
  assert.deepEqual(JSON.parse(others[1]?.body ?? ""), payment);
  assert.match(told, /paid back/);
});

test("support pays nothing back without a yes, and doesn't try again when nobody knows", async () => {
  const paid = () => ({ body: "ok" });
  const refused = await supportAsked(() => ({ body: "no" }), paid);
  assert.equal(refused.others.length, 1);
  assert.match(refused.told, /not paid back.*no/);
  const silent = await supportAsked(() => ({ after: 4 * DAY, body: "yes" }), paid);
  assert.equal(silent.others.length, 1);
  assert.match(silent.told, /not paid back.*timedOut/);
  const lost = await supportAsked(
    () => ({ body: "yes" }),
    () => ({ code: "unknown", error: "nobody knows" }),
  );
  assert.equal(lost.others.length, 2);
  assert.match(lost.told, /may be paid back or not/);
});

test("the researcher gives each part to a helper, and answers from what they found", async () => {
  const world = await example("researcher");
  world.heard = async ({ make }) => {
    if (!make) return;
    const helper = { agent: "b".repeat(32), helper: make.name };
    if (make.message === "costs") return void world.inbox.push({ from: helper, failed: 1 });
    const other = await example("researcher");
    other.answer = inTurn([[use("a", "search", { query: "x" })], [say(`found ${make.message}`)]]);
    const { reason } = await other.message(make.message, { agent: "a".repeat(32) });
    assert.equal(reason, undefined);
    const [sent] = other.did as [{ send: { to: string; message: string } }];
    assert.equal(sent.send.to, "a".repeat(32));
    world.inbox.push({ from: helper, body: sent.send.message });
  };
  const parts = JSON.stringify({ elements: ["history", "costs"] });
  world.answer = inTurn([[say(parts)], [say("In short: yes.")]]);
  assert.equal((await world.message("Is it worth it?")).result, "In short: yes.");
  const notes = JSON.stringify(models(world).at(-1));
  assert.match(notes, /found history.*Nothing was found for part 1/);
  assert.deepEqual(
    world.did.map((effect) => Object.entries(effect).map(([kind, { name }]) => `${kind} ${name}`)[0]),
    ["make part 0", "make part 1", "end part 0", "end part 1"],
  );
});

test("the agent by hand takes one short turn for each answer, and none is lost", async () => {
  const world = await example("by-hand");
  const uses = [use("one", "search", { query: "a" }), use("two", "search", { query: "b" })];
  const contents = [uses, [say("Both found.")]];
  let refused = false;
  world.answer = (call) => {
    if (isModel(call) && !refused) {
      refused = true;
      return { status: 529, body: "busy" };
    }
    if (call.url.endsWith("q=b")) return { after: 60_000, code: "failed", error: "no such address" };
    return inTurn(contents, () => ({ after: 1_000, body: "found a" }))(call);
  };
  await world.message("look for a and b");
  await world.next();
  await world.next();
  await world.next();
  await world.message("and hurry");
  while (world.waits.length > 0) assert.equal((await world.next()).steps, 1);

  assert.equal(world.values.answer, "Both found.");
  const last = models(world).at(-1)?.messages.at(-1)?.content;
  assert.deepEqual(last, [
    { type: "tool_result", tool_use_id: "one", content: "found a", is_error: false },
    { type: "tool_result", tool_use_id: "two", content: "no such address", is_error: true },
    { type: "text", text: "and hurry" },
  ]);
});

test("the writer says why its model gave no answer", async () => {
  const world = await example("writer");
  world.answer = () => ({ code: "noMoney", error: "it could cost more than is left today" });
  assert.match((await world.message("hi")).reason ?? "", /more than is left today/);
});

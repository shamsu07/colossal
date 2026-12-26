import assert from "node:assert/strict";
import { test } from "node:test";

import type { Context, Event } from "../src/index.ts";
import { agentWith } from "./world.ts";

const DAY = 86_400_000;

/** Keeps what came, as a text where it is a response. */
async function keep(event: Event, { state }: Context) {
  const told = event.kind === "answer" ? { ...event, response: await event.response.text() } : event;
  state.list("came").append(told);
}

test("what later starts ends in an event of a later turn", async () => {
  const world = await agentWith((_, { later }) => {
    later.ask("refund", { cost: 840 }, "3 days");
    later.fetch("model", "https://model.example/", { method: "POST", body: "why?", colossal: { sending: "once" } });
    later.wake("nap", "1 day");
    return "started";
  }, keep);
  world.person = () => ({ after: 2 * DAY, body: { yes: true } });
  assert.equal((await world.message("")).result, "started");
  for (let turns = 0; turns < 3; turns += 1) await world.next();
  assert.deepEqual(world.lists.came, [
    { kind: "answer", name: "model", response: "ok" },
    { kind: "wake", name: "nap" },
    { kind: "said", name: "refund", words: { yes: true } },
  ]);
  const [{ body, sending } = {}] = world.calls;
  assert.deepEqual([body, sending], ["why?", "once"]);
  assert.deepEqual(world.waits, []);
});

test("bytes that are no text arrive as they are, also in a later turn", async () => {
  const world = await agentWith(
    () => {},
    async (event, { state }) => {
      if (event.kind === "answer") state.set("bytes", [...new Uint8Array(await event.response.arrayBuffer())]);
    },
  );
  await world.turn({ call: { tag: "1.1/picture", status: 200, headers: [], bytes: "/wA=" } });
  assert.deepEqual(world.values.bytes, [255, 0]);
});

test("what comes to nothing says why, in this turn or a later one", async () => {
  const world = await agentWith(async (stays, { later, sleep }) => {
    later.fetch("pay", "tool:bank/pay");
    later.ask("sure?", "sure?", "1 minute");
    if (stays) await sleep("1 hour");
  }, keep);
  world.answer = () => ({ code: "unknown", error: "nobody knows" });
  world.person = () => ({ after: DAY });
  const lost = [
    { kind: "lost", name: "pay", reason: "unknown", error: "nobody knows" },
    { kind: "lost", name: "sure?", reason: "timedOut", error: "nothing came before the deadline" },
  ];
  await world.message(true);
  assert.deepEqual(world.lists.came, lost);
  await world.message(false);
  await world.next();
  await world.next();
  assert.deepEqual(world.lists.came, [...lost, ...lost]);
});

test("events that come while a handler works wait until it is done, and none is lost with the turn", async () => {
  const world = await agentWith(
    async (_, { later, state, sleep }) => {
      const steps = state.list("steps");
      later.wake("one", "1 second");
      later.wake("two", "2 seconds");
      await sleep("5 seconds");
      steps.append("handler done");
      return "reply";
    },
    async (event, { state, sleep }) => {
      const name = "name" in event ? event.name : event.kind;
      state.list("steps").append(`${name} begins`);
      await sleep("1 minute");
      state.list("steps").append(`${name} ends`);
    },
  );
  assert.equal((await world.message("")).result, "reply");
  assert.deepEqual(world.lists.steps, ["handler done", "one begins", "one ends", "two begins", "two ends"]);
});

test("a message that comes back doesn't disturb the handler that sent it", async () => {
  const world = await agentWith(
    async (_, { send, state, sleep }) => {
      send("gone", "hello");
      await sleep("5 seconds");
      state.list("steps").append("handler done");
      return "reply";
    },
    (event, { state }) => state.list("steps").append(event.kind),
  );
  world.gone = ["gone"];
  assert.equal((await world.message("")).result, "reply");
  assert.deepEqual(world.lists.steps, ["handler done", "returned"]);
});

test("helpers that fail and messages that come back are events", async () => {
  const world = await agentWith(() => {}, keep);
  await world.turn({ message: { from: { agent: "b", helper: "part 1" }, failed: 3 } });
  await world.turn({ returned: { to: "c" } });
  assert.deepEqual(world.lists.came, [
    { kind: "failed", helper: "part 1", turn: 3 },
    { kind: "returned", to: "c" },
  ]);
});

test("cancel stops all that has the name, from this turn and from earlier ones", async () => {
  const world = await agentWith((message, { later }) => {
    if (message === "start") {
      later.wake("nap", "1 day");
      later.ask("nap", "still there?");
      later.wake("other", "2 days");
      return;
    }
    later.wake("nap", "1 hour");
    later.fetch("nap", "https://model.example/", { method: "POST", body: "why?" });
    later.cancel("nap");
    later.cancel("nap");
    later.wake("nap", "3 days");
  }, keep);
  await world.message("start");
  await world.message("again");
  assert.deepEqual([world.waits.length, world.calls], [2, []]);
  await world.next();
  await world.next();
  assert.deepEqual(world.lists.came, [
    { kind: "wake", name: "other" },
    { kind: "wake", name: "nap" },
  ]);
});

test("an event that nothing takes is in the log, and the turn goes on", async () => {
  const world = await agentWith((_, { later }) => later.wake("nap", 5));
  await world.message("");
  const { reason, log } = await world.next();
  assert.equal(reason, undefined);
  assert.match(log.join(), /Give agent\(\) a second function for it: \{"kind":"wake","name":"nap"\}/);
});

test("a mistake in what later is asked for fails the turn", async () => {
  const fails = async (handler: (message: string, context: Context) => void) =>
    (await (await agentWith(handler)).message("")).reason ?? "";
  assert.match(await fails((_, { later }) => later.fetch("call", "no address")), /^TypeError/);
  assert.match(await fails((_, { later }) => later.wake("nap", new Date("never"))), /^RangeError/);
  const large = await fails((_, { later }) =>
    later.fetch("call", "https://a.example/", { method: "POST", body: "a".repeat(9 << 20) }),
  );
  assert.match(large, /^RangeError: a step can say 8 MB at most/);
});

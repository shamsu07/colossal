import assert from "node:assert/strict";
import { test } from "node:test";

import { agentWith } from "./world.ts";

const HOUR = 3_600_000;
const DAY = 24 * HOUR;

test("a handler gets a message and who sent it, and what it returns is the reply", async () => {
  const world = await agentWith((message, { from, id }) => ({ message, from, id }));
  const { result } = await world.message({ hello: "é" });
  assert.deepEqual(result, { message: { hello: "é" }, from: { caller: "7" }, id: "a".repeat(32) });
  const other = await world.message("hi", { agent: "b".repeat(32) });
  assert.deepEqual((other.result as { from: object }).from, { agent: "b".repeat(32) });
});

test("state goes on from turn to turn, unless the turn fails", async () => {
  const world = await agentWith(async (message, { state, sleep }) => {
    const talk = state.list<string>("talk");
    talk.append(message);
    state.set("last", message);
    await sleep("1 second");
    if (message === "bad") throw new Error("no good");
    return [talk.all(), state.get("last")];
  });
  assert.deepEqual((await world.message("one")).result, [["one"], "one"]);
  assert.match((await world.message("bad")).reason ?? "", /^Error: no good/);
  assert.deepEqual((await world.message("two")).result, [["one", "two"], "two"]);
});

test("a person is asked for a week, a message is waited for an hour, and any other time can be said", async () => {
  const world = await agentWith(async (_, { ask, receive }) => {
    const began = Date.now();
    const late = async (wait: Promise<unknown>) =>
      wait.then(
        () => "came",
        (error) => [reasonOf(error), Date.now() - began],
      );
    return [
      await late(receive()),
      await late(receive("2 minutes")),
      await late(ask({ cost: 840 })),
      await late(ask("quick?", new Date(Date.now() + 5))),
    ];
  });
  const questions: unknown[] = [];
  world.person = (question) => {
    questions.push(question);
    return { after: 30 * DAY, body: "sorry" };
  };
  const { result } = await world.message("");
  const times = [HOUR, HOUR + 120_000, HOUR + 120_000 + 7 * DAY, HOUR + 120_000 + 7 * DAY + 5];
  assert.deepEqual(
    result,
    times.map((time) => ["timedOut", time]),
  );
  assert.deepEqual(questions, [{ cost: 840 }, "quick?"]);
});

test("a person's words and the next messages come into the turn", async () => {
  const world = await agentWith(async (_, { ask, receive }) => [
    await ask<string>("may I?"),
    await receive(),
    await receive(),
  ]);
  world.inbox = [
    { from: { agent: "b" }, body: { found: 1 } },
    { from: { agent: "c", helper: "d" }, failed: 4 },
  ];
  const { result } = await world.message("");
  assert.deepEqual(result, [
    "yes",
    { from: { agent: "b" }, message: { found: 1 } },
    { from: { agent: "c", helper: "d" }, failed: 4 },
  ]);
});

test("sleep has no upper limit, and wakes at a date too", async () => {
  const world = await agentWith(async (_, { sleep }) => {
    const began = Date.now();
    await sleep("60 days");
    const first = Date.now() - began;
    await sleep(new Date(Date.now() + 5));
    await sleep(new Date(0));
    return [first, Date.now() - began];
  });
  assert.deepEqual((await world.message("")).result, [60 * DAY, 60 * DAY + 5]);
});

test("a time that is none is an error that says how to write one", async () => {
  const world = await agentWith(async (_, { sleep, ask, receive }) => {
    const [wrong, never] = [Number.NaN, new Date("never")];
    const waits = [
      ...["3 dayz", "soon", "constructor"].map((time) => sleep(time as "3 days")),
      sleep(wrong),
      ask("", never),
      receive(never),
    ];
    return Promise.all(waits.map((wait) => wait.catch(({ name, message }) => `${name}: ${message}`)));
  });
  assert.deepEqual((await world.message("")).result, [
    'RangeError: "3 dayz" is no time. Write it as in "3 days" or "90 seconds".',
    'RangeError: "soon" is no time. Write it as in "3 days" or "90 seconds".',
    'RangeError: "constructor" is no time. Write it as in "3 days" or "90 seconds".',
    ...Array(3).fill("RangeError: this is no time, but a Date or a number that went wrong"),
  ]);
});

test("what is left is told in dollars and milliseconds", async () => {
  const world = await agentWith((_, { left }) => left());
  assert.deepEqual((await world.message("")).result, { money: 5, bytes: 1_000, time: 1_000 });
});

test("the signal aborts at half of the turn's time", async () => {
  const world = await agentWith(async (_, { signal, sleep }) => {
    let naps = 0;
    for (; !signal.aborted; naps += 1) await sleep(5);
    return [naps, signal.reason.name];
  });
  world.ran = 100_000;
  assert.deepEqual((await world.message("")).result, [5, "TimeoutError"]);
});

test("helpers are made, written to and ended by name, and others are written to by id", async () => {
  const world = await agentWith((_, { helpers, send, from }) => {
    helpers.make("one", { find: "a" });
    helpers.make("two", "b", "17");
    helpers.send("one", "more");
    helpers.end("two");
    send(from.agent ?? "nobody", undefined);
  });
  await world.message("", { agent: "b".repeat(32) });
  assert.deepEqual(world.did, [
    { make: { name: "one", message: { find: "a" } } },
    { make: { name: "two", program: "17", message: "b" } },
    { send: { to: "one", message: "more" } },
    { end: { name: "two" } },
    { send: { to: "b".repeat(32), message: null } },
  ]);
});

test("when a handler returns, what nobody waits for is cancelled", async () => {
  const world = await agentWith(async (_, { ask, sleep }) => {
    fetch("https://slow.example/");
    return Promise.race([ask("may I?"), sleep("1 minute").then(() => "nobody said anything")]);
  });
  world.answer = world.person = () => ({ after: HOUR, body: "late" });
  assert.equal((await world.message("")).result, "nobody said anything");
  assert.deepEqual(world.waits, []);
});

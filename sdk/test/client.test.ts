// The client against a made-up `fetch`, for what a cluster seldom does. How it does with a real one is in
// `cluster/client.ts`.
import assert from "node:assert/strict";
import { afterEach, beforeEach, mock, test } from "node:test";
import { inspect } from "node:util";

import { ColossalError, connect, newId } from "../src/client.ts";

const key = `colossal_1_2_${"5ec2e7".repeat(11).slice(2)}`;
const address = ["https://one.example", "https://two.example"];
const MINUTE = 60_000;

interface Sent {
  method: string;
  url: URL;
  id: string | null;
  body: unknown;
  at: number;
}
type Answer = (sent: Sent, signal: AbortSignal) => Response | Promise<Response>;

const realFetch = globalThis.fetch;
let sent: Sent[];

/** Answers the requests one after the other, and all others like the last one. */
function answer(...answers: Answer[]) {
  globalThis.fetch = async (input, init) => {
    const request = new Request(input, init);
    assert.equal(request.headers.get("authorization"), `Bearer ${key}`);
    const { method, headers, url } = request;
    const text = await request.text();
    const body = text === "" ? undefined : JSON.parse(text);
    const one = { method, url: new URL(url), id: headers.get("idempotency-key"), body, at: Date.now() };
    sent.push(one);
    const next = answers[Math.min(sent.length, answers.length) - 1];
    assert.ok(next && init?.signal);
    // What is made up here has no redirects, and a real one would follow them.
    assert.equal(init.redirect, "manual");
    return next(one, init.signal);
  };
}

const json = (body: unknown, status = 200) => Response.json(body, { status });
const state = (body: object) => () => json({ id: "", ...body });
const waiting = () => json({ state: "waiting" }, 202);
const answered = (reply: unknown) => state({ state: "answered", reply });
const problem = (code: string, status: number, headers: Record<string, string> = {}) => {
  return () => Response.json({ error: { code, message: `it is ${code}` } }, { status, headers });
};
const unreachable = () => Promise.reject(new TypeError("fetch failed"));
const silent: Answer = (_, signal) => new Promise((_, reject) => (signal.onabort = () => reject(signal.reason)));

const event = (name: string, data: object) => `event: ${name}\ndata: ${JSON.stringify(data)}\n\n`;
const begins = event("request", { state: "waiting" });
const ends = (reply: unknown) => event("request", { state: "answered", reply });
const says = (attempt: number, text: string, call = "1.1.0") => event("text", { call, attempt, tool: "claude", text });

/** A stream that comes in such pieces, and then breaks or stays silent if the events don't end it. */
function events(text: string, { piece = text.length, end = "break", left = () => {} } = {}): Answer {
  return (_, signal) => {
    let rest = new TextEncoder().encode(text);
    const body = new ReadableStream<Uint8Array>({
      start: (stream) => signal.addEventListener("abort", () => stream.error(signal.reason)),
      pull(stream) {
        if (rest.length > 0) stream.enqueue(rest.subarray(0, piece));
        else if (end === "break") stream.error(new TypeError("terminated"));
        rest = rest.subarray(piece);
      },
      cancel: left,
    });
    return new Response(body, { headers: { "content-type": "text/event-stream" } });
  };
}

/** Lets time pass, a second at once, until this is over. */
async function over<Result>(work: Promise<Result>): Promise<Result> {
  let isOver = false;
  const end = () => {
    isOver = true;
  };
  work.then(end, end);
  for (let turns = 0; !isOver; turns += 1) {
    assert.ok(turns < 20_000, "it never ends");
    for (let turn = 0; turn < 5; turn += 1) await new Promise(setImmediate);
    if (!isOver) mock.timers.tick(1_000);
  }
  return work;
}

async function all<Item>(items: AsyncIterable<Item>): Promise<Item[]> {
  const found: Item[] = [];
  for await (const item of items) found.push(item);
  return found;
}

const errorOf = (work: Promise<unknown>) =>
  over(
    work.then(
      () => assert.fail("it worked"),
      (error: unknown) => {
        assert.ok(error instanceof ColossalError, `${error}`);
        assert.ok(!inspect(error, { depth: 9 }).includes(key.slice(-20)), "the key is in the error");
        return error;
      },
    ),
  );

beforeEach(() => {
  sent = [];
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: Date.UTC(2026, 11, 27) });
});
afterEach(() => {
  mock.timers.reset();
  globalThis.fetch = realFetch;
});

const anna = connect({ address, key }).agent("anna", { program: "support" });

test("a message without an answer is sent again under its id, to the next machine", async () => {
  answer(unreachable, problem("ask_again", 503, { "retry-after": "3" }), problem("busy", 503), state({ record: 7 }));
  const id = await over(anna.send({ order: 17 }));
  assert.deepEqual(
    sent.map(({ url }) => url.host),
    ["one.example", "two.example", "one.example", "two.example"],
  );
  for (const { method, url, id: under, body } of sent) {
    assert.deepEqual([method, url.pathname, under], ["POST", "/v1/agents/anna/messages", id]);
    assert.deepEqual(body, { text: { order: 17 }, program: "support" });
  }
  const [, second, third] = sent;
  assert.ok(second && third && third.at - second.at >= 3_000, "it came back before it was told to");
});

test("requests that fail together all go to the next machine", async () => {
  answer(({ url }) => (url.host === "one.example" ? unreachable() : json({})));
  const colossal = connect({ address, key });
  await over(Promise.all(["a", "b", "c", "d"].map((name) => colossal.agent(name).send("hi"))));
  assert.equal(sent.length, 8);
});

test("a reply that takes hours comes, and is just what the agent returned", async () => {
  for (const reply of ["42", 42, null, { "a b": ["\n", 1.5] }]) {
    sent = [];
    const late: Answer = ({ at }) => (at < started + 200 * MINUTE ? waiting() : answered(reply)());
    const started = Date.now();
    answer(waiting, async (one, signal) => {
      await new Promise<void>((resolve) => setTimeout(resolve, 20_000));
      return late({ ...one, at: Date.now() }, signal);
    });
    assert.deepEqual(await over(anna.ask("think")), reply);
    const [first, ...others] = sent;
    assert.equal(first?.url.search, "?wait=20");
    for (const { method, url } of others)
      assert.deepEqual([method, url.pathname], ["GET", `/v1/requests/${first?.id}`]);
  }
});

test("after a minute without an answer the client says so, and with the id one can go on", async () => {
  answer(unreachable);
  const began = Date.now();
  const error = await errorOf(anna.ask("hi"));
  assert.deepEqual([error.code, error.canRetry, error.id], ["unreachable", true, sent[0]?.id]);
  assert.match(error.message, /one\.example or https:\/\/two\.example/);
  assert.ok(Date.now() - began >= MINUTE - 5_000 && Date.now() - began < 2 * MINUTE);

  answer(answered("hello"));
  assert.equal(await over(anna.ask("hi", { id: error.id })), "hello");
  assert.equal(new Set(sent.map(({ id }) => id)).size, 1);
});

test("what fails again the next time fails at once", async () => {
  const strange = () => new Response("<h1>Welcome</h1>", { headers: { "content-type": "text/html" } });
  const elsewhere = () => new Response(null, { status: 301, headers: { location: "https://three.example" } });
  const cases: [Answer, string, boolean][] = [
    [problem("bad_request", 400), "bad_request", false],
    [problem("denied", 401), "denied", false],
    [problem("full", 507), "full", true],
    [strange, "not_colossal", false],
    [elsewhere, "not_colossal", false],
    [problem("busy", 503, { "retry-after": "3600" }), "busy", true],
  ];
  for (const [response, code, canRetry] of cases) {
    sent = [];
    answer(response);
    const error = await errorOf(anna.send("hi"));
    assert.deepEqual([error.code, error.canRetry, sent.length], [code, canRetry, 1]);
  }
});

test("what can't be sent is not tried again and again", async () => {
  answer(state({}));
  await assert.rejects(anna.send({ order: 17n }), TypeError);
  await assert.rejects(anna.send("hi", { id: "a\nb" }), TypeError);
  assert.equal(sent.length, 0);
});

test("an answer that is cut off is asked for again", async () => {
  const cut = () => new Response('{"state": "answe', { headers: { "content-type": "application/json" } });
  const proxy = () => new Response("Bad gateway", { status: 502 });
  answer(cut, proxy, answered("hello"));
  assert.equal(await over(anna.ask("hi")), "hello");
});

test("a machine that says nothing is left for the next one", async () => {
  answer(silent, answered("hello"));
  const began = Date.now();
  assert.equal(await over(anna.ask("hi")), "hello");
  assert.ok(Date.now() - began < MINUTE);
  assert.notEqual(sent[1]?.url.host, sent[0]?.url.host);
});

test("a signal ends a wait and a pause at once, with its own reason", async () => {
  for (const response of [silent, unreachable, problem("busy", 503, { "retry-after": "30" })]) {
    answer(response);
    const stop = new AbortController();
    const work = anna.ask("hi", { signal: stop.signal });
    for (let turn = 0; turn < 20; turn += 1) await new Promise(setImmediate);
    stop.abort("enough");
    await assert.rejects(work, (reason) => reason === "enough");
  }
  sent = [];
  await assert.rejects(anna.ask("hi", { signal: AbortSignal.abort("no") }), (reason) => reason === "no");
  assert.equal(sent.length, 0);
});

test("a turn without a reply is an error that says why", async () => {
  const cases: [object, string, string | undefined][] = [
    [{ state: "failed", why: "threw", reason: "Error: no order 17" }, "failed", "threw"],
    [{ state: "put_aside" }, "put_aside", undefined],
    [{ state: "deleted" }, "deleted", undefined],
    [{ state: "done" }, "no_request", undefined],
  ];
  for (const [settled, code, why] of cases) {
    answer(state(settled));
    const error = await errorOf(anna.ask("hi"));
    assert.deepEqual([error.code, error.why, error.canRetry], [code, why, false]);
  }
  answer(events(begins + event("request", { state: "failed", why: "broke", reason: "it took too long" })));
  const error = await errorOf(all(anna.stream("hi")));
  assert.deepEqual([error.code, error.why], ["failed", "broke"]);
  assert.match(error.message, /it took too long/);
});

const text = (words: string, call = "1.1.0") => ({ kind: "text", call, tool: "claude", text: words });
const again = { kind: "again", call: "1.1.0", tool: "claude" };
const missed = { kind: "missed" };
const reply = (words: string) => ({ kind: "reply", reply: words });

test("a stream is the same however it is cut", async () => {
  const parts = `${begins}:\n\n${says(1, "Grüße 🦏")}${event("missed", {})}${says(1, "\n\n")}${ends("Hi")}`;
  for (const piece of [1, 2, 3, 7, 1_000]) {
    answer(events(parts, { piece }));
    const heard = await over(all(anna.stream("hi")));
    assert.deepEqual(heard, [text("Grüße 🦏"), missed, text("\n\n"), reply("Hi")]);
  }
});

test("a stream that breaks goes on under the same id, and says what is missing or starts over", async () => {
  const other = says(1, "beside", "1.1.1");
  answer(
    events(begins + says(1, "on") + other),
    unreachable,
    events(`${begins}${says(2, "o")}${says(1, "late")}${says(2, "ne")}${says(1, "it", "1.1.1")}`),
    events(ends("one")),
  );
  const heard = await over(all(anna.stream("count")));
  const first = [text("on"), text("beside", "1.1.1")];
  const second = [missed, again, text("o"), text("ne"), text("it", "1.1.1")];
  assert.deepEqual(heard, [...first, ...second, missed, reply("one")]);
  assert.equal(new Set(sent.map(({ id }) => id)).size, 1);
});

test("a stream that comes back in the middle of another attempt says that its start is missing", async () => {
  answer(events(begins + says(1, "on")), events(begins + event("missed", {}) + says(2, "e") + ends("one")));
  const heard = await over(all(anna.stream("count")));
  // Whoever forgets the first attempt at `again` has to hear only then that "e" isn't all of the second.
  assert.deepEqual(heard, [text("on"), missed, missed, again, missed, text("e"), reply("one")]);
});

test("a stream says once that a call is made again", async () => {
  const told = event("again", { call: "1.1.0", attempt: 2, tool: "claude" });
  answer(events(begins + says(1, "on") + told + says(2, "one") + ends("one")));
  const heard = await over(all(anna.stream("count")));
  assert.deepEqual(heard, [text("on"), again, text("one"), reply("one")]);
});

test("a stream that falls silent is left, and one that breaks for a minute ends with an error", async () => {
  answer(events(begins + says(1, "on"), { end: "silence" }), events(says(1, "e") + ends("one")));
  const heard = await over(all(anna.stream("count")));
  assert.deepEqual(heard, [text("on"), missed, text("e"), reply("one")]);

  answer(events(begins));
  const error = await errorOf(all(anna.stream("count")));
  assert.deepEqual([error.code, error.canRetry], ["unreachable", true]);
});

test("a stream that breaks after more than an hour still brings the reply", async () => {
  answer(events(begins), problem("request_expired", 409), waiting, answered("at last"));
  assert.deepEqual(await over(all(anna.stream("think"))), [missed, reply("at last")]);
  assert.deepEqual(
    sent.map(({ method }) => method),
    ["POST", "POST", "GET", "GET"],
  );
});

test("a reader who leaves a stream ends its request", async () => {
  let hasLeft = false;
  const left = () => {
    hasLeft = true;
  };
  answer(events(begins + says(1, "on"), { end: "silence", left }));
  for await (const part of anna.stream("count")) {
    assert.deepEqual(part, text("on"));
    break;
  }
  assert.ok(hasLeft);
});

test("lists come over all their pages, also over an empty one", async () => {
  const pages = [{ items: [{ name: "a" }], next: "a b&c" }, { items: [], next: "d" }, { items: [{ name: "e" }] }].map(
    (page) => () => json(page),
  );
  answer(...pages);
  const colossal = connect({ address, key }).in("support/a%2Fb/@anna");
  assert.deepEqual(await over(all(colossal.agents())), [{ name: "a" }, { name: "e" }]);
  assert.deepEqual(
    sent.map(({ url }) => [url.searchParams.get("in"), url.searchParams.get("after")]),
    [
      ["support/a%2Fb/@anna", null],
      ["support/a%2Fb/@anna", "a b&c"],
      ["support/a%2Fb/@anna", "d"],
    ],
  );

  sent = [];
  answer(
    () => json({ from: 1, items: ["b", "c"], length: 4 }),
    () => json({ from: 3, items: ["d"], length: 4 }),
  );
  assert.deepEqual(await over(all(anna.list("kept", { from: 1 }))), ["b", "c", "d"]);
  assert.deepEqual(
    sent.map(({ url }) => url.search),
    ["?from=1", "?from=3"],
  );
});

test("a value that isn't there is undefined, and an agent that isn't there an error", async () => {
  answer(problem("no_value", 404), problem("no_agent", 404));
  assert.equal(await anna.value("color"), undefined);
  assert.equal((await errorOf(anna.value("color"))).code, "no_agent");
});

test("a name can't lead to another address", async () => {
  answer(state({}));
  const colossal = connect({ address, key });
  await colossal.agent("@a/../b?c#d%2F").send("hi");
  assert.equal(sent[0]?.url.pathname, "/v1/agents/%40a%2F..%2Fb%3Fc%23d%252F/messages");
  for (const name of ["", ".", "..", "\ud83e"]) {
    assert.throws(() => colossal.agent(name), { name: "ColossalError", code: "bad_name" });
  }
});

test("a wrong key or address is told apart at once, and isn't in the error", () => {
  const wrong = [
    { address, key: `${key}\n` },
    { address, key: "hunter2" },
    { address: key, key: address[0] ?? "" },
    { address: key, key },
    { address: `https://${key}@one.example`, key },
    { address: `https://one.example/?key=${key}`, key },
    { address: [], key },
  ];
  for (const given of wrong) {
    assert.throws(
      () => connect(given),
      (error) => error instanceof TypeError && !/hunter2|5ec2e7/.test(inspect(error)),
    );
  }
  answer(state({}));
  assert.doesNotThrow(() => connect({ address: "http://localhost:7000/colossal/", key }));
  assert.ok(!inspect(connect({ address, key }), { depth: 9, showHidden: true }).includes("5ec2e7"));
});

test("ids are new each time, and begin with the time", () => {
  const ids = Array.from({ length: 1_000 }, newId);
  assert.equal(new Set(ids).size, ids.length);
  const time = Date.now().toString(16).padStart(12, "0");
  for (const id of ids) {
    assert.match(id, /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    assert.equal(id.replaceAll("-", "").slice(0, 12), time);
  }
});

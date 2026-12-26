import assert from "node:assert/strict";
import { test } from "node:test";

import { bundle } from "../src/bundle/index.ts";
import { inTurn, models, say, use } from "./model.ts";
import { type Answer, agentWith, type Call, worldOf } from "./world.ts";

const search = {
  name: "repo.search",
  title: "Search",
  description: "Searches",
  inputSchema: { type: "object", properties: { query: { type: "string" } }, required: ["query"] },
};

interface Request {
  id?: string;
  method: string;
  params: { name?: string; arguments?: unknown; cursor?: string; _meta?: Record<string, unknown> };
}

const headerOf = (call: Call, name: string) => call.headers.find(([header]) => header === name)?.[1];
const requestOf = (call: Call): Request => JSON.parse(call.body ?? "");
const asked = (calls: Call[]) => calls.map((call) => requestOf(call).method);

/** A server of 2026-07-28. `results` has what each method brings. */
const modern =
  (results: (request: Request) => object) =>
  (call: Call): Answer => {
    const request = requestOf(call);
    assert.equal(headerOf(call, "mcp-protocol-version"), "2026-07-28");
    assert.equal(request.params._meta?.["io.modelcontextprotocol/protocolVersion"], "2026-07-28");
    assert.equal(headerOf(call, "mcp-method"), request.method);
    assert.equal(headerOf(call, "accept"), "application/json, text/event-stream");
    return { body: { jsonrpc: "2.0", id: request.id, result: results(request) } };
  };

/** A server from before that, with sessions, which answers in streams. `sessions` are those that it remembers. */
const legacy =
  (results: (request: Request) => object, sessions: Set<string>) =>
  (call: Call): Answer => {
    const request = requestOf(call);
    const session = headerOf(call, "mcp-session-id");
    if (request.method === "initialize") {
      const next = `session ${sessions.size + 1}`;
      sessions.add(next);
      const result = { protocolVersion: "2025-06-18", capabilities: {}, serverInfo: {} };
      return { headers: { "mcp-session-id": next }, body: { jsonrpc: "2.0", id: request.id, result } };
    }
    const refuse = (status: number, message: string) => ({
      status,
      body: { jsonrpc: "2.0", error: { code: -32000, message } },
    });
    if (session === undefined) return refuse(400, "Bad Request: Server not initialized");
    if (!sessions.has(session)) return refuse(404, "Session not found");
    assert.equal(headerOf(call, "mcp-protocol-version"), "2025-06-18");
    if (request.id === undefined) return { status: 202, body: "" };
    const progress = { jsonrpc: "2.0", method: "notifications/progress", params: {} };
    const answer = { jsonrpc: "2.0", id: request.id, result: results(request) };
    return {
      body: `event: message\r\ndata: ${JSON.stringify(progress)}\r\n\r\n: hold on\n\ndata: ${JSON.stringify(answer)}\n\n`,
    };
  };

const results = ({ method, params }: Request) =>
  method === "tools/list"
    ? { tools: [search] }
    : { content: [{ type: "text", text: `found ${JSON.stringify(params.arguments)}` }] };

const askOne = () =>
  agentWith(async (query) => {
    const tools = await mcp("github");
    return tools.repo_search?.execute({ query });
  });

test("the tools of a server can be listed and called", async () => {
  const world = await askOne();
  world.answer = modern(results);
  assert.equal((await world.message("a")).result, 'found {"query":"a"}');
  assert.deepEqual(
    world.calls.map(({ method, url }) => [method, url]),
    Array(2).fill(["POST", "tool:github"]),
  );
  assert.equal(headerOf(world.calls[1] as Call, "mcp-name"), "repo.search");
});

test("an older server gets its handshake once, and a new one when it has forgotten the session", async () => {
  const world = await askOne();
  const sessions = new Set<string>();
  world.answer = legacy(results, sessions);
  assert.equal((await world.message("a")).result, 'found {"query":"a"}');
  const handshake = ["tools/list", "initialize", "notifications/initialized"];
  assert.deepEqual(asked(world.calls.splice(0)), [...handshake, "tools/list", "tools/call"]);
  await world.message("b");
  assert.deepEqual(asked(world.calls.splice(0)), ["tools/call"]);
  sessions.clear();
  sessions.add("another's");
  assert.equal((await world.message("c")).result, 'found {"query":"c"}');
  assert.deepEqual(asked(world.calls.splice(0)), ["tools/call", "tools/call", ...handshake.slice(1), "tools/call"]);
  await world.message("d");
  assert.deepEqual(asked(world.calls), ["tools/call"]);
});

test("the list is kept for as long as the server says, or an hour, and beyond that if the server is down", async () => {
  const world = await agentWith(async () => Object.keys(await mcp("github")));
  let ttlMs: number | undefined = 5_000;
  world.answer = modern(() => ({ tools: [search], ttlMs }));
  const lists = async (after: number) => {
    world.now += after;
    const before = world.calls.length;
    assert.deepEqual((await world.message("")).result, ["repo_search"]);
    return world.calls.length - before;
  };
  assert.deepEqual([await lists(0), await lists(4_000), await lists(2_000)], [1, 0, 1]);
  ttlMs = undefined;
  assert.deepEqual([await lists(6_000), await lists(3_500_000), await lists(200_000)], [1, 0, 1]);
  world.answer = () => ({ status: 503, body: "busy" });
  world.now += 4_000_000;
  const { result, log } = await world.message("");
  assert.deepEqual(result, ["repo_search"]);
  assert.match(log.join(), /github doesn't say which tools it has.*answered 503: busy/s);
});

test("a server that was never reached fails the turn, and says so", async () => {
  const world = await agentWith(() => "unused", undefined, ["github"]);
  world.answer = () => ({ status: 401, body: "who are you?" });
  assert.match((await world.message("")).reason ?? "", /the MCP server github answered 401: who are you\?/);
  assert.equal(world.calls.length, 1);
});

test("a list may have several pages", async () => {
  const world = await agentWith(async () => Object.keys(await mcp("github")));
  world.answer = modern(({ params: { cursor } }) =>
    cursor === "more"
      ? { tools: [{ ...search, name: "two" }] }
      : { tools: [{ ...search, name: "one" }], nextCursor: "more" },
  );
  assert.deepEqual((await world.message("")).result, ["one", "two"]);
});

test("the servers that a program names while it loads give every handler their tools", async () => {
  const world = await agentWith(
    (_, { tools }) => Object.keys(tools),
    (_, { tools, state }) => state.set("tools", Object.keys(tools)),
    ["github", "linear"],
  );
  world.answer = modern(results);
  assert.deepEqual((await world.message("")).result, ["github_repo_search", "linear_repo_search"]);
  await world.turn({ returned: { to: "b" } });
  assert.deepEqual(world.values.tools, ["github_repo_search", "linear_repo_search"]);
  assert.equal(world.calls.length, 2);
});

test("a tool brings its text or whatever else it returns, and throws what went wrong", async () => {
  const world = await askOne();
  const text = (text: string) => ({ type: "text", text });
  const image = { type: "image", data: "", mimeType: "image/png" };
  let result: object = { content: [text("one"), text("two")] };
  world.answer = modern((request) => (request.method === "tools/list" ? results(request) : result));
  assert.equal((await world.message("")).result, "one\ntwo");
  result = { content: [text("one"), image] };
  assert.deepEqual((await world.message("")).result, [text("one"), image]);
  result = { content: [text("no such repository")], isError: true };
  assert.match((await world.message("")).reason ?? "", /^Error: no such repository/);
  result = { resultType: "input_required", inputRequests: {} };
  assert.match((await world.message("")).reason ?? "", /asks for more than its input/);
});

test("a server gets the parts of the input that it wants in headers", async () => {
  const world = await agentWith(async (input) => (await mcp("sql")).run?.execute(input));
  const part = (header: string, type = "string") => ({ type, "x-mcp-header": header });
  const inputSchema = {
    type: "object",
    properties: {
      region: part("Region"),
      name: part("Name"),
      where: { type: "object", properties: { row: part("Row", "integer") } },
      none: part("None"),
    },
  };
  const wrong = [
    { properties: { rate: part("Rate", "number") } },
    { properties: { a: part("Same"), b: part("same") } },
    { properties: { a: part("two words") } },
    { properties: { all: { type: "array", items: part("Item") } } },
  ].map((schema, index) => ({ name: `wrong${index}`, inputSchema: schema }));
  world.answer = modern(({ method }) =>
    method === "tools/list" ? { tools: [{ name: "run", inputSchema }, ...wrong] } : { content: [] },
  );
  const { log } = await world.message({ region: "us-west1", name: "Zoë", where: { row: 7 }, none: null });
  const headers = world.calls[1]?.headers.filter(([name]) => name.startsWith("mcp-param-"));
  assert.deepEqual(headers, [
    ["mcp-param-name", "=?base64?Wm/Dqw==?="],
    ["mcp-param-region", "us-west1"],
    ["mcp-param-row", "7"],
  ]);
  assert.deepEqual(
    log.map((line) => line.match(/the tool (\w+) of sql is left out/)?.[1]),
    wrong.map(({ name }) => name),
  );
});

test("the AI SDK takes the tools as they are", async () => {
  const { text } = await bundle(new URL("programs/tools.ts", import.meta.url).pathname);
  const world = await worldOf(text);
  const contents = [[use("a", "github_repo_search", { query: "x" })], [say("Found it.")]];
  world.answer = inTurn(contents, modern(results));
  const { result, reason } = await world.message("look for x");
  assert.equal(result, "Found it.", reason);
  const [first, second] = models(world);
  const { inputSchema, description } = search;
  // That it takes nothing else is what the AI SDK adds.
  const input_schema = { ...inputSchema, additionalProperties: false };
  assert.deepEqual(first?.tools, [{ name: "github_repo_search", description, input_schema }]);
  assert.match(JSON.stringify(second?.messages.at(-1)), /found \{.*query.*x/);
});

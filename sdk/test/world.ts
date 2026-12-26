// A small kernel for one agent, for tests. Its program is thrown away at every wait and runs again from what
// was saved, and has to come to the same each time. Time passes only when nothing else is left to do.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { build } from "esbuild";
import { program } from "../src/bundle/program.ts";
import { type Outside, Program } from "../src/engine.ts";
import type { agent, mcp as mcpType, reasonOf as reasonOfType } from "../src/index.ts";

declare global {
  // What the functions that a test hands to `begin` find besides what they are given.
  var mcp: typeof mcpType;
  var reasonOf: typeof reasonOfType;
}

const built = (name: string) => new URL(`../../engine/target/${name}`, import.meta.url);
export const engine = await WebAssembly.compile(await readFile(built("engine.wasm")));
export const adapter = await readFile(built("adapter.js"), "utf8");

export interface Call {
  tag: string | number;
  method: string;
  url: string;
  headers: [string, string][];
  body?: string;
  sending?: string;
  deadline?: number;
}

/** What comes of a call or a question, and after how many milliseconds. */
export type Answer = { after?: number } & (
  | { status?: number; headers?: Record<string, string>; body?: unknown }
  | { code: string; error: string }
);

type Kind = "call" | "ask" | "receive" | "timer";
type Effect = { [kind in string]: Record<string, unknown> };

interface Wait {
  kind: Kind;
  tag: string | number;
  turn: number;
  at: number;
  end: object;
}

export interface Turn {
  result?: unknown;
  reason?: string;
  log: string[];
  steps: number;
}

export class World {
  now = Date.UTC(2026, 11, 26);
  values: Record<string, unknown> = {};
  lists: Record<string, unknown[]> = {};
  /** The messages that wait for a `receive`. */
  inbox: object[] = [];
  /** Every effect that is no write, no wait and no call: messages, helpers. */
  did: Effect[] = [];
  calls: Call[] = [];
  /** What each step of a turn takes of its second, in microseconds. */
  ran = 5_000;
  answer: (call: Call) => Answer = () => ({ body: "ok" });
  /** The ids of agents that aren't there. What the open turn sends them comes back. */
  gone: string[] = [];
  /** Hears of all that is in `did`, before the turn goes on. */
  heard: (effect: Effect) => Promise<void> = async () => {};
  /** What a person says. */
  person: (question: unknown) => Answer = () => ({ body: "yes" });
  waits: Wait[] = [];
  readonly #start: Uint8Array;
  #turns = 0;
  /** Messages of the open turn that came back. */
  #returned: object[] = [];

  constructor(start: Uint8Array) {
    this.#start = start;
  }

  /** The turn that begins with this message. */
  message(body: unknown, from: object = { caller: "7" }): Promise<Turn> {
    return this.turn({ message: { from, body } });
  }

  /** Lets time pass until something ends that an earlier turn waits for, and runs the turn that begins with it. */
  next(): Promise<Turn> {
    const event = this.#pass(this.waits);
    assert(event, "nothing is left to wait for");
    return this.turn(event);
  }

  async turn(first: object): Promise<Turn> {
    this.#turns += 1;
    const [values, lists] = [structuredClone(this.values), structuredClone(this.lists)];
    const lengths = Object.fromEntries(Object.entries(lists).map(([name, items]) => [name, items.length]));
    const waits = this.waits.filter(({ tag }) => typeof tag === "string").map(({ kind, tag }) => ({ [kind]: tag }));
    const turn = { number: this.#turns, agent: "a".repeat(32), values, lists: lengths, complete: true, waits };
    const saved: { input: string; time: number; outcome: string }[] = [];
    const log: string[] = [];
    let event: object | undefined = { turn, ...first };
    for (;;) {
      assert(event, `the turn waits for nothing: ${JSON.stringify(this.waits)}`);
      assert(saved.length < 1_000, "the turn doesn't end");
      const outside = { time: 0, random: seeded(0), read: reader(lists), log: () => {} } as Outside;
      const program = await Program.from(engine, this.#start, outside);
      for (const [step, { input, time, outcome }] of saved.entries()) {
        Object.assign(outside, { time, random: seeded(step) });
        assert.equal(program.step(input), outcome, `step ${step} came to something else when it ran again`);
      }
      Object.assign(outside, { time: this.now, random: seeded(saved.length), log: (line: string) => log.push(line) });
      const time = 1_000_000 - this.ran * saved.length;
      const input = JSON.stringify({ left: { money: 5e9, bytes: 1_000, time }, ...event });
      const text = program.step(input);
      saved.push({ input, time: this.now, outcome: text });
      const { status, result, reason, effects } = JSON.parse(text);
      if (status === "failed") return this.#end({ values, lists }, { reason, log, steps: saved.length });
      for (const effect of effects) await this.#do(effect);
      if (status === "done") return this.#end(this, { result, log, steps: saved.length });
      // What an earlier turn asked for ends in a later one, never in this one.
      event = this.#returned.shift() ?? this.#pass(this.waits.filter((wait) => wait.turn === turn.number));
    }
  }

  #end({ values, lists }: Pick<World, "values" | "lists">, turn: Turn): Turn {
    Object.assign(this, { values, lists });
    // The kernel leaves these to the program, but one that fails can't.
    if (turn.reason !== undefined) this.waits = this.waits.filter(({ tag }) => typeof tag === "string");
    const left = this.waits.filter(({ tag }) => typeof tag === "number");
    assert.deepEqual(left, [], "the turn left something open that nobody waits for");
    return turn;
  }

  /** Lets time pass until the first of these waits ends. */
  #pass(waits: Wait[]): object | undefined {
    const [wait] = waits.toSorted((one, other) => one.at - other.at);
    if (!wait) return undefined;
    this.waits.splice(this.waits.indexOf(wait), 1);
    this.now = Math.max(this.now, wait.at);
    return { [wait.kind]: { tag: wait.tag, ...wait.end } };
  }

  async #do(effect: Effect) {
    // biome-ignore lint/suspicious/noExplicitAny: the engine's README has the parts of each effect
    const [[kind, what]] = Object.entries(effect) as [[string, any]];
    if (kind === "set") this.values[what.name] = what.value;
    else if (kind === "delete") delete this.values[what.name];
    else if (kind === "append") this.lists[what.name] = [...(this.lists[what.name] ?? []), ...what.items];
    else if (kind === "cut") this.lists[what.name]?.splice(0, what.count);
    else if (kind === "cancel") this.#cancel(what);
    else if (kind === "timer") this.#wait(kind, what.tag, what.at, {});
    else if (kind === "call") {
      this.calls.push(what);
      this.#wait(kind, what.tag, ...this.#ending(this.answer(what), what.deadline, true));
    } else if (kind === "ask") {
      this.#wait(kind, what.tag, ...this.#ending(this.person(what.question), what.deadline, false));
    } else if (kind === "receive") {
      const message = this.inbox.shift();
      this.#wait(kind, what.tag, ...(message ? ([this.now, message] as [number, object]) : late(what.deadline)));
    } else if (kind === "send" && this.gone.includes(what.to)) this.#returned.push({ returned: { to: what.to } });
    else {
      this.did.push(effect);
      await this.heard(effect);
    }
  }

  /** When and how a wait ends that gets this answer. */
  #ending({ after = 10, ...answer }: Answer, deadline = Number.POSITIVE_INFINITY, isCall: boolean): [number, object] {
    if (this.now + after > deadline) return late(deadline);
    if ("code" in answer) return [this.now + after, answer];
    const { status = 200, headers = {}, body } = answer;
    const text = typeof body === "string" ? body : JSON.stringify(body);
    return [this.now + after, isCall ? { status, headers: Object.entries(headers), body: text } : { body }];
  }

  #wait(kind: Kind, tag: string | number, at: number, end: object) {
    const isOpen = this.waits.some((wait) => wait.kind === kind && wait.tag === tag);
    assert(!isOpen, `two waits have the tag ${tag}`);
    this.waits.push({ kind, tag, turn: this.#turns, at, end });
  }

  #cancel(what: Record<string, string | number>) {
    const [[kind, tag]] = Object.entries(what) as [[string, string | number]];
    const index = this.waits.findIndex((wait) => wait.kind === kind && wait.tag === tag);
    assert(index >= 0, `nothing waits for ${kind} ${tag}`);
    this.waits.splice(index, 1);
  }
}

const late = (deadline: number): [number, object] => [
  deadline,
  { error: "nothing came before the deadline", code: "timedOut" },
];

function seeded(step: number) {
  let blocks = 0;
  return (bytes: Uint8Array) => {
    for (let at = 0; at < bytes.length; at += 32) {
      const block = createHash("sha256").update(`${step} ${blocks++}`).digest();
      bytes.set(block.subarray(0, bytes.length - at), at);
    }
  };
}

const reader = (lists: Record<string, unknown[]>) => (what: string) => {
  const { list } = JSON.parse(what);
  return list && JSON.stringify(lists[list.name]?.slice(list.from, list.to));
};

/** A world with an agent whose program is this script. */
export async function worldOf(...scripts: string[]): Promise<World> {
  const outside = { time: 0, random: seeded(0), read: () => undefined, log: () => {} };
  const { memory } = await Program.load(engine, [adapter, ...scripts], outside);
  return new World(memory.slice());
}

/** The library, whose names the scripts after it find as globals. */
const { outputFiles } = await build({
  ...program({ name: "none", setup() {} }),
  stdin: {
    contents: 'import * as all from "./src/index.ts"; Object.assign(globalThis, all);',
    resolveDir: new URL("..", import.meta.url).pathname,
  },
  write: false,
});
const library = outputFiles[0]?.text ?? "";

type Handlers = Parameters<typeof agent>;

/**
 * A world with an agent that has these handlers. They run in the engine, so they see nothing of the test
 * around them. `servers` are the MCP servers that the program names while it loads.
 */
export function agentWith(
  // biome-ignore lint/suspicious/noExplicitAny: each test knows its own messages
  onMessage: (message: any, context: Parameters<Handlers[0]>[1]) => unknown,
  onEvent?: Handlers[1],
  servers: string[] = [],
): Promise<World> {
  const named = servers.map((server) => `mcp(${JSON.stringify(server)});`).join("");
  return worldOf(library, `${named} agent(${onMessage}, ${onEvent});`);
}

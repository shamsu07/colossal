// One agent, as the app around it sees it.
import type { Agent } from "../agent.ts";
import { ColossalError, type FailedWhy, passes } from "./errors.ts";
import type { ServerEvent } from "./events.ts";
import { newId } from "./id.ts";
import type { AgentDetail } from "./views.ts";
import { type Asked, Pauses, type Problem, WAIT, type Wire } from "./wire.ts";

/** What everything takes that asks the cluster for something. */
export interface Reading {
  /** Stops waiting, as in `AbortSignal.timeout(5_000)`, and throws its reason. What was sent already still counts. */
  signal?: AbortSignal | undefined;
}

/** The same for everything that changes something. */
export interface Changing extends Reading {
  /** From `newId()` or from an error, for something that may have been sent before. */
  id?: string | undefined;
}

/** What comes while an agent works on a message, and at last its reply. */
export type Part<Reply> =
  /** What a model says, in pieces. `call` tells calls apart, since an agent may make several at once. */
  | { kind: "text"; call: string; tool: string; text: string }
  /** The same from a tool whose way of writing nobody knows: a piece of the answer's body. */
  | { kind: "raw"; call: string; tool: string; text: string }
  /** The call is made once more, so forget what came of it. */
  | { kind: "again"; call: string; tool: string }
  /** Some of what was said is missing here. The reply is whole. */
  | { kind: "missed" }
  | { kind: "reply"; reply: Reply };

/** What is left of a value after JSON: a `Date` is a string, for one. */
type AsJson<Value> = Value extends { toJSON(): infer Json }
  ? Json
  : Value extends object
    ? { [Key in keyof Value]: AsJson<Value[Key]> }
    : Value;

/** What an agent wants to hear, from its type. */
export type MessageOf<Program> = Program extends Agent<infer Message, unknown> ? Message : unknown;
/** What it replies. One that returns nothing replies `null`. */
export type ReplyOf<Program> =
  Program extends Agent<unknown, infer Reply> ? (Reply extends void ? null : AsJson<Reply>) : unknown;

type State<Reply> =
  | { state: "waiting" | "put_aside" | "deleted" }
  | { state: "answered"; reply: Reply }
  | { state: "failed"; why: FailedWhy; reason: string };

interface Spoken {
  call: string;
  attempt: number;
  tool: string;
  text: string;
}

/** A stream that lasted for so long has worked, whatever ended it. */
const LASTED = 1_000;

/** An agent by its name. What this sends arrives once, however often the network fails. */
export class RemoteAgent<Message = unknown, Reply = unknown> {
  readonly #wire: Wire;
  readonly #path: string;
  readonly #place: string | undefined;
  readonly #program: string | undefined;

  constructor(
    wire: Wire,
    { name, place, program }: { name: string; place: string | undefined; program: string | undefined },
  ) {
    this.#wire = wire;
    this.#path = `/v1/agents/${part(name)}`;
    this.#place = place;
    this.#program = program;
  }

  /** Writes to the agent, and returns the message's id once it is saved. `reply` waits for what comes of it. */
  async send(message: Message, { id = newId(), signal }: Changing = {}): Promise<string> {
    await this.#wire.json(this.#message(message, { id, signal }));
    return id;
  }

  /** Writes to the agent and waits for its reply, also for days if it asks a person. */
  async ask(message: Message, { id = newId(), signal }: Changing = {}): Promise<Reply> {
    const state: State<Reply> = await this.#wire.json(this.#message(message, { id, signal }, WAIT));
    return state.state === "waiting" ? this.reply(id, { signal }) : replyIn(state, id);
  }

  /** Waits for the reply to the message with this id. It is kept for an hour. */
  async reply(id: string, { signal }: Reading = {}): Promise<Reply> {
    const path = `/v1/requests/${part(id)}`;
    for (;;) {
      const state: State<Reply> = await this.#wire.json({ method: "GET", path, query: { wait: WAIT }, id, signal });
      if (state.state !== "waiting") return replyIn(state, id);
    }
  }

  /**
   * Writes to the agent and brings what its models say as they say it, and at last the reply. If the connection
   * breaks it goes on, and says what is missing. It takes a key with the right `read`.
   */
  async *stream(message: Message, { id = newId(), signal }: Changing = {}): AsyncGenerator<Part<Reply>, void> {
    const asked = this.#message(message, { id, signal });
    const heard = new Heard<Reply>(id);
    let events = await this.#wire.events(asked);
    let pauses = new Pauses(signal);
    for (;;) {
      const began = Date.now();
      let error = new ColossalError("unreachable", "the connection ended before the reply was there", { id });
      try {
        for await (const event of events) {
          yield* heard.partsOf(event);
          if (heard.isOver) return;
        }
      } catch (cause) {
        // The connection may break behind the last event, too.
        if (heard.isOver) return;
        signal?.throwIfAborted();
        if (cause instanceof ColossalError) error = cause;
        if (!passes(error.code)) throw error;
      }
      if (Date.now() - began > LASTED) pauses = new Pauses(signal);
      await pauses.next(error);
      // Nobody can say what was said meanwhile.
      yield { kind: "missed" };
      try {
        events = await this.#wire.events(asked);
      } catch {
        // After an hour the message can't be sent again, but it arrived, so its reply can still come.
        yield { kind: "reply", reply: await this.reply(id, { signal }) };
        return;
      }
    }
  }

  /** Looks at the agent: how it stands, what it waits for, and why it does nothing. */
  look({ signal }: Reading = {}): Promise<AgentDetail> {
    return this.#wire.json(this.#get("/why", signal));
  }

  /** Reads one of the values in the agent's `state`, or undefined if there is none. */
  async value<Value = unknown>(name: string, { signal }: Reading = {}): Promise<Value | undefined> {
    try {
      const { value } = await this.#wire.json<{ value: Value }>(this.#get(`/values/${part(name)}`, signal));
      return value;
    } catch (error) {
      if (error instanceof ColossalError && error.code === "no_value") return undefined;
      throw error;
    }
  }

  /** The names of all values. */
  values({ signal }: Reading = {}): AsyncGenerator<{ name: string; bytes: number }> {
    return this.#wire.items(this.#get("/values", signal));
  }

  /** The items of one of the lists in the agent's `state`, `from` a place on, which is 0 for the first. */
  async *list<Item = unknown>(
    name: string,
    { from = 0, signal }: Reading & { from?: number } = {},
  ): AsyncGenerator<Item> {
    const asked = this.#get(`/lists/${part(name)}`, signal);
    let page: { items: Item[]; length: number };
    do {
      page = await this.#wire.json({ ...asked, query: { ...asked.query, from } });
      yield* page.items;
      from += page.items.length;
    } while (from < page.length);
  }

  /** The names of all lists, and how many items each has. */
  lists({ signal }: Reading = {}): AsyncGenerator<{ name: string; length: number }> {
    return this.#wire.items(this.#get("/lists", signal));
  }

  /** Keeps the agent from taking steps until someone resumes it. Messages still arrive. */
  hold(changing?: Changing): Promise<void> {
    return this.#change("POST", "/hold", changing);
  }

  /** Lets an agent go on that is held. */
  resume(changing?: Changing): Promise<void> {
    return this.#change("POST", "/resume", changing);
  }

  /** Ends the agent and its helpers for good, with all that they keep. */
  end(changing?: Changing): Promise<void> {
    return this.#change("DELETE", "", changing);
  }

  #message(message: Message, { id, signal }: Changing, wait?: number): Asked {
    // As the library in the agent has it, undefined is null.
    const body = { text: message ?? null, program: this.#program };
    return { method: "POST", path: `${this.#path}/messages`, query: { in: this.#place, wait }, body, id, signal };
  }

  #get(path: string, signal: AbortSignal | undefined): Asked {
    return { method: "GET", path: this.#path + path, query: { in: this.#place }, signal };
  }

  async #change(method: "POST" | "DELETE", path: string, { id = newId(), signal }: Changing = {}) {
    await this.#wire.json({ method, path: this.#path + path, query: { in: this.#place }, id, signal });
  }
}

/** What one reader has heard, over all their connections. */
class Heard<Reply> {
  /** Whether the reply is there. */
  isOver = false;
  readonly #id: string;
  /** Whether this connection began in the middle of what is said, or lost some of it. */
  #hasGap = false;
  /** The last attempt of each call. */
  readonly #attempts = new Map<string, number>();

  constructor(id: string) {
    this.#id = id;
  }

  *partsOf({ name, data }: ServerEvent): Generator<Part<Reply>, void> {
    switch (name) {
      case "request": {
        const state = data as State<Reply>;
        if (state.state === "waiting") {
          this.#hasGap = false;
          return;
        }
        const reply = replyIn(state, this.#id);
        this.isOver = true;
        yield { kind: "reply", reply };
        return;
      }
      case "text":
      case "raw":
      case "again": {
        const { call, attempt, tool, text } = data as Spoken;
        const last = this.#attempts.get(call) ?? attempt;
        // Late word of an attempt that was given up.
        if (attempt < last) return;
        this.#attempts.set(call, attempt);
        if (attempt > last || name === "again") yield { kind: "again", call, tool };
        if (name === "again") return;
        // It was said before the client knew of the new attempt, but it is about that one.
        if (attempt > last && this.#hasGap) yield { kind: "missed" };
        yield { kind: name, call, tool, text };
        return;
      }
      case "missed":
        this.#hasGap = true;
        yield { kind: "missed" };
        return;
      case "error": {
        const { code, message } = (data as Problem).error;
        throw new ColossalError(code, message, { id: this.#id });
      }
    }
  }
}

function replyIn<Reply>(state: State<Reply>, id: string): Reply {
  switch (state.state) {
    case "answered":
      return state.reply;
    case "failed":
      throw new ColossalError("failed", `the turn failed: ${state.reason}`, { id, why: state.why });
    case "put_aside":
      throw new ColossalError("put_aside", "nobody will reply: a person ended the turn, or the agent ended", { id });
    case "deleted":
      throw new ColossalError("deleted", "the agent was deleted, and its reply with it", { id });
    default:
      throw new ColossalError("no_request", "there is no reply, since this was no message", { id });
  }
}

/** A name as one part of a path. */
export function part(name: string): string {
  // An address can't have these. It would lead somewhere else.
  if (/^\.{0,2}$/.test(name) || !name.isWellFormed())
    throw new ColossalError("bad_name", `"${name}" can't be a name in an address`);
  return encodeURIComponent(name);
}

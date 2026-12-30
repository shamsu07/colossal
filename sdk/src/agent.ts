// `agent`, and what a handler gets.
import { type BuiltinContext, builtin, type Said, type Sender, type State } from "./builtin.ts";
import { type Event, eventOf, type Later, openLater } from "./later.ts";
import { type Tools, toolsOfAll } from "./mcp.ts";
import { momentOf, type When } from "./time.ts";

/** What is left of the agent's limits. */
export interface Left {
  /** In dollars, and `Infinity` without a limit. */
  money: number;
  /** What the agent may still store. */
  bytes: number;
  /** Milliseconds of a processor that this turn may still run. Waiting takes none. */
  time: number;
}

/** Agents that this one makes. They end with it, and can't write to anyone else until a door is opened for them. */
export interface Helpers {
  /** Makes a helper and gives it its first message. It runs this same program, unless you name another. */
  make(name: string, message: unknown, program?: string): void;
  /** Writes to a helper. */
  send(name: string, message: unknown): void;
  /** Ends a helper and deletes what it kept. */
  end(name: string): void;
}

/** What `receive` brings: a message, or word that a turn of the helper `from` failed. */
export type Received = { from: Sender; message: unknown } | { from: Sender; failed: number };

/** What a handler gets besides the message or the event. */
export interface Context {
  /** The agent's own id, under which other agents can write to it. */
  id: string;
  /** Named values and lists that the agent keeps between turns. */
  state: State;
  /** Agents of its own, by the names that it gives them. */
  helpers: Helpers;
  /** The tools of all MCP servers that the program names outside of its handlers with `mcp`. */
  tools: Tools;
  /** Things whose end comes as an event of its own, also after this turn. */
  later: Later;
  /** Aborts once half of the turn's processor time is spent: save what matters, and go on in a later turn. */
  signal: AbortSignal;
  /** Writes to another agent, by its id. */
  send(to: string, message: unknown): void;
  /** Asks a person, and waits a week at most if you say nothing else. Waiting costs nothing. */
  ask<Answer = unknown>(question: unknown, until?: When): Promise<Answer>;
  /** Waits. Unlike the time of `setTimeout`, this one has no upper limit. */
  sleep(until: When): Promise<void>;
  /** Takes the agent's next message into this turn, whoever sends it, and waits an hour if you say nothing else. */
  receive(until?: When): Promise<Received>;
  /** Looks at what is left of the agent's limits. */
  left(): Left;
}

/** What the handler of a message gets. */
export interface MessageContext extends Context {
  /** Who wrote the message. Answer an agent with `send(from.agent, ...)`. */
  from: Sender;
}

/** What an app that writes to the agent needs of it: the types of its messages and of its replies. */
export interface Agent<Message, Reply> {
  /** Only the types. There is no such value. */
  readonly types?: { message: Message; reply: Reply };
}

/**
 * Makes this program an agent. Call it once, while the program loads.
 *
 * `onMessage` gets each message that begins a turn. What it returns is the reply to a caller outside: a text, or
 * any other value that JSON can hold. To another agent nothing goes by itself, or two agents could answer each
 * other for ever.
 *
 * `onEvent` gets everything else: the ends of what `later` started, helpers that failed, and messages that came
 * back. Events that come while a handler still works wait until it is done.
 *
 * **What a turn does.** At every `await` that waits for something outside, the kernel saves what the program
 * asked for and sends it. Then the program may be thrown away. It runs again from the saved answers, so use
 * `fetch`, the clock and random numbers as you like, but keep nothing in global variables from turn to turn.
 *
 * - **When the handler returns,** whatever it started without waiting for it is cancelled. Only what it started
 *   with `later` goes on.
 * - **When it throws,** the turn fails. The state is then as it was before the turn, and what the program asked
 *   for since the last wait doesn't happen. Calls and messages that went out earlier can't be taken back.
 *
 * What a message holds is up to whoever sends it. The type that you give it is a promise that nobody checks.
 */
export function agent<Message = unknown, Reply = unknown>(
  onMessage: (message: Message, context: MessageContext) => Reply,
  onEvent?: (event: Event, context: Context) => unknown,
): Agent<Message, Awaited<Reply>> {
  const hear = onEvent ?? ignore;
  /** The events that come while a handler works, if one does. */
  let waiting: Event[] | undefined;

  async function work(context: BuiltinContext, handle: (context: Context) => unknown): Promise<unknown> {
    const events: Event[] = [];
    waiting = events;
    const more = await openContext(context, (event) => events.push(event));
    const reply = await handle(more);
    // Lets what the handler started last fail the turn if it can't be asked for.
    await new Promise((resolve) => setImmediate(resolve));
    // More may come while one is handled.
    for (const event of events) await hear(event, more);
    waiting = undefined;
    return reply;
  }

  builtin.agent(
    (body, context) => work(context, (more) => onMessage(body as Message, Object.assign(more, { from: context.from }))),
    async (raw, context) => {
      const event = eventOf(raw);
      if (waiting) waiting.push(event);
      else await work(context, (more) => hear(event, more));
    },
  );
  return {};
}

function ignore(event: Event) {
  console.warn("nothing takes this event. Give agent() a second function for it:", event);
}

async function openContext(context: BuiltinContext, take: (event: Event) => void): Promise<Context> {
  const { state, limits, turn } = context;
  return {
    id: turn.agent,
    state,
    tools: await toolsOfAll(state),
    later: openLater(context, take),
    get signal() {
      return limits.signal;
    },
    helpers: {
      make: (name, message, program) => builtin.make(name, message, program === undefined ? undefined : { program }),
      send: builtin.send,
      end: builtin.end,
    },
    send: builtin.send,
    ask: async <Answer>(question: unknown, until: When = "1 week") =>
      (await builtin.ask(question, { deadline: momentOf(until) })) as Answer,
    sleep,
    receive: async (until = "1 hour") => receivedOf(await builtin.receive({ deadline: momentOf(until) })),
    left() {
      const { money, bytes, time } = limits.left();
      return { money: money === undefined ? Number.POSITIVE_INFINITY : money / 1e9, bytes, time: time / 1e3 };
    },
  };
}

const receivedOf = (said: Said): Received => ("failed" in said ? said : { from: said.from, message: said.body });

/** The longest that a timer of JavaScript waits. */
const LONGEST = 2 ** 31 - 1;

async function sleep(until: When) {
  const at = momentOf(until);
  const pause = (time: number) => new Promise((resolve) => setTimeout(resolve, time));
  while (at - Date.now() > LONGEST) await pause(LONGEST);
  await pause(at - Date.now());
}

// What the engine gives every program, with types. engine/README.md, "What a library builds on", describes it.

/** Who wrote a message: another agent, by its id, or a caller outside. */
export interface Sender {
  agent?: string;
  /** What this agent called it, if it made it as its helper. */
  helper?: string;
  caller?: string;
}

/** Why something that was asked for came to nothing. */
export type Reason = "failed" | "unknown" | "timedOut" | "noMoney" | "refused" | "tooLarge" | "unreadable";

/** What a call may say on top of what `fetch` knows. It can only ask for less than its tool allows. */
export interface CallTerms {
  /** How often the call may go out if nobody knows whether it did: `keyed` repeats it under one key. */
  sending?: "once" | "keyed" | "repeat";
  /** The largest answer, in bytes. */
  room?: number;
  /** When to give up, in milliseconds since 1970. */
  deadline?: number;
}

/** A message, or word that a helper failed in the turn with this number. */
export type Said = { from: Sender; body: unknown } | { from: Sender; failed: number };

/** The end of a wait. */
export type End<Way> = { tag: string } & (Way | { error: string; code: Reason });

/** What a turn can begin with, besides a message. */
export type RawEvent =
  | { message: { from: Sender; failed: number } }
  | { returned: { to: string } }
  | { call: End<{ status: number; headers: [string, string][]; body?: string; bytes?: string }> }
  | { ask: End<{ body: unknown }> }
  | { timer: { tag: string } };

export type WaitKind = "call" | "ask" | "receive" | "timer";

export interface BuiltinContext {
  state: State;
  limits: {
    left(): { money?: number; bytes: number; time: number };
    readonly signal: AbortSignal;
  };
  turn: { number: number; agent: string; waits: Partial<Record<WaitKind, string>>[] };
}

/** The agent's own named values and lists. A turn's writes count for later turns once it is done. */
export interface State {
  /** Reads a value, or undefined if there is none. */
  get<Value = unknown>(name: string): Value | undefined;
  /** Keeps a value of up to 1 MB, as JSON. */
  set(name: string, value: unknown): void;
  delete(name: string): void;
  /** Opens a list, which is empty at first. Its items are `any`, so that a framework takes them as they are. */
  // biome-ignore lint/suspicious/noExplicitAny: a conversation goes to a framework, which has a type of its own for it
  list<Item = any>(name: string): List<Item>;
}

/** Items in a row, such as a conversation. To append one costs the same however many there are. */
export interface List<Item> {
  readonly length: number;
  all(): Item[];
  append(...items: Item[]): void;
  /** Takes this many items off the front. */
  cut(count: number): void;
}

export interface Builtin {
  agent(
    onMessage: (body: unknown, context: BuiltinContext & { from: Sender }) => unknown,
    onEvent: (event: RawEvent, context: BuiltinContext) => unknown,
  ): void;
  ask(question: unknown, terms: { deadline: number; name?: string }): Promise<unknown>;
  receive(terms: { deadline: number }): Promise<Said>;
  timer(name: string, at: number): Promise<void>;
  cancel(waiting: Partial<Record<WaitKind, string>>): void;
  send(to: string, message: unknown): void;
  make(name: string, message: unknown, more?: { program: string }): void;
  end(name: string): void;
}

declare global {
  interface RequestInit {
    /** What only a call from an agent can say. */
    colossal?: CallTerms & { name?: string };
  }
}

const found = process.getBuiltinModule("colossal") as Builtin | undefined;
if (!found) throw new Error('"colossal" works inside of Colossal only. Bundle this agent with colossal-bundle.');
export const builtin: Builtin = found;

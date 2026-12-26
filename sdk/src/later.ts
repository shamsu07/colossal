// What goes on after the turn that asked for it, and the events in which it ends.
//
// Every wait gets a tag of its own, since the kernel cancels the newest one with a tag. The tag holds the
// turn's number, which no other turn has, and the name that the author chose.
import { type BuiltinContext, builtin, type RawEvent, type Reason, type WaitKind } from "./builtin.ts";
import { reasonOf } from "./errors.ts";
import { momentOf, type When } from "./time.ts";

/** What reaches an agent besides messages. The second function that `agent` takes gets it. */
export type Event =
  /** The answer to a call of `later.fetch`. */
  | { kind: "answer"; name: string; response: Response }
  /** What a person said to a question of `later.ask`. */
  | { kind: "said"; name: string; words: unknown }
  /** The time of a `later.wake` has come. */
  | { kind: "wake"; name: string }
  /** A call or a question of `later` came to nothing. */
  | { kind: "lost"; name: string; reason: Reason; error: string }
  /** The turn with this number failed in the helper with this name. */
  | { kind: "failed"; helper: string; turn: number }
  /** A message came back, since there is no agent with this id, or no helper with this name. */
  | { kind: "returned"; to: string };

/** Things to start in this turn whose end comes as an event of its own, also after the turn. */
export interface Later {
  /** Makes a call, as `fetch` does. */
  fetch(name: string, input: string | URL | Request, init?: RequestInit): void;
  /** Asks a person, and waits a week at most if you say nothing else. */
  ask(name: string, question: unknown, until?: When): void;
  /** Wakes the agent. */
  wake(name: string, when: When): void;
  /** Stops waiting for all that has this name. An end that is on its way already still comes. */
  cancel(name: string): void;
}

export function openLater({ turn }: BuiltinContext, take: (event: Event) => void): Later {
  /** How to stop each wait that is open, by its tag. */
  const open = new Map<string, () => void>();
  for (const wait of turn.waits) for (const tag of Object.values(wait)) open.set(tag, () => builtin.cancel(wait));
  let last = 0;

  /** Once the turn is over, `eventOf` gets the end instead. */
  async function start(kind: WaitKind, name: string, begin: (tag: string, signal: AbortSignal) => Promise<Event>) {
    last += 1;
    const tag = `${turn.number}.${last}/${name}`;
    const stopping = new AbortController();
    open.set(tag, () => {
      stopping.abort();
      // A call hears of the signal, also if it isn't on its way yet.
      if (kind !== "call") builtin.cancel({ [kind]: tag });
    });
    try {
      const event = await begin(tag, stopping.signal);
      open.delete(tag);
      take(event);
    } catch (error) {
      if (stopping.signal.aborted) return;
      open.delete(tag);
      const reason = reasonOf(error);
      // The author's own mistake, which fails the turn since nobody handles it.
      if (!reason || !(error instanceof Error)) throw error;
      const { message } = error.cause instanceof Error ? error.cause : error;
      take({ kind: "lost", name, reason, error: message });
    }
  }

  return {
    fetch(name, input, init) {
      const request = new Request(input, init);
      start("call", name, async (tag, stopped) => {
        const signal = AbortSignal.any([request.signal, stopped]);
        const response = await fetch(request, { signal, colossal: { ...init?.colossal, name: tag } });
        return { kind: "answer", name, response };
      });
    },
    ask(name, question, until = "1 week") {
      const deadline = momentOf(until);
      start("ask", name, async (tag) => {
        const words = await builtin.ask(question, { deadline, name: tag });
        return { kind: "said", name, words };
      });
    },
    wake(name, when) {
      const at = momentOf(when);
      start("timer", name, async (tag) => {
        await builtin.timer(tag, at);
        return { kind: "wake", name };
      });
    },
    cancel(name) {
      for (const [tag, stop] of open) {
        if (nameIn(tag) !== name) continue;
        open.delete(tag);
        stop();
      }
    },
  };
}

/** The name in a tag. A program that uses the built-in module itself has tags that are nothing but names. */
const nameIn = (tag: string) => tag.replace(/^\d+\.\d+\//, "");

/** Puts into our words what no program waits for any more. */
export function eventOf(raw: RawEvent): Event {
  if ("message" in raw) return { kind: "failed", helper: raw.message.from.helper ?? "", turn: raw.message.failed };
  if ("returned" in raw) return { kind: "returned", to: raw.returned.to };
  if ("timer" in raw) return { kind: "wake", name: nameIn(raw.timer.tag) };
  const end = "call" in raw ? raw.call : raw.ask;
  const name = nameIn(end.tag);
  if ("error" in end) return { kind: "lost", name, reason: end.code, error: end.error };
  if (!("status" in end)) return { kind: "said", name, words: end.body };
  const body = end.bytes === undefined ? end.body : Uint8Array.fromBase64(end.bytes);
  return { kind: "answer", name, response: new Response(body ?? null, end) };
}

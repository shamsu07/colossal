// Requests to a cluster: which machine to ask, and when to ask again.
import { ColossalError, type ErrorCode, passes } from "./errors.ts";
import { eventsOf, type ServerEvent } from "./events.ts";

export interface Asked {
  method: "GET" | "POST" | "DELETE";
  path: string;
  /** For `?`. What is undefined is left out. */
  query?: Record<string, string | number | undefined>;
  body?: unknown;
  /** Of a change, which is made once under it. Errors have it, too. */
  id?: string | undefined;
  signal?: AbortSignal | undefined;
}

/** How long a machine takes at most to say that there is no reply yet, in seconds. */
export const WAIT = 20;
/** After so long without a word, a machine or the way to it is gone. In a stream it says something every 15 seconds. */
const SILENCE = (WAIT + 10) * 1_000;
/** For how long the client tries again before it says what is wrong. */
const PATIENCE = 60_000;
const LONGEST_PAUSE = 5_000;

const KEY = /^colossal_\d+_\d+_[0-9a-f]{64}$/;

export class Wire {
  readonly #addresses: string[];
  readonly #key: string;
  /** Counts the addresses that failed. The next request goes to the one that worked last. */
  #turn = 0;

  constructor(addresses: string[], key: string) {
    // These errors don't have what they are about, since that may be the key.
    if (!KEY.test(key)) throw new TypeError("this is no key of Colossal: colossal_, two numbers and 64 more digits");
    if (addresses.length === 0) throw new TypeError("a cluster has an address");
    this.#addresses = addresses.map(originOf);
    this.#key = key;
  }

  /** Asks until there is an answer. */
  json<Answer>(asked: Asked): Promise<Answer> {
    return this.#until(asked, "application/json", async (response, silence) => {
      const answer = await response.json();
      silence.end();
      return answer as Answer;
    });
  }

  /** Asks until a stream begins. It ends when the connection does, whatever is missing. */
  events(asked: Asked): Promise<AsyncGenerator<ServerEvent>> {
    return this.#until(asked, "text/event-stream", async ({ body }, silence) => heard(body, silence));
  }

  /** All that is on the pages of a list. */
  async *items<Item>(asked: Asked): AsyncGenerator<Item> {
    let after: string | undefined;
    do {
      const page: { items: Item[]; next?: string } = await this.json({ ...asked, query: { ...asked.query, after } });
      yield* page.items;
      after = page.next;
    } while (after !== undefined);
  }

  async #until<Result>(
    asked: Asked,
    accept: string,
    read: (response: Response, silence: Silence) => Promise<Result>,
  ): Promise<Result> {
    // Whatever can't be sent fails here, and not again and again below.
    const request = this.#request(asked, accept);
    const pauses = new Pauses(asked.signal);
    for (;;) {
      asked.signal?.throwIfAborted();
      const silence = new Silence(asked.signal);
      const turn = this.#turn;
      let error: ColossalError;
      let after = 0;
      try {
        const response = await fetch(this.#address() + pathOf(asked), { ...request, signal: silence.signal });
        silence.begin();
        const isAnswer = response.ok && response.headers.get("content-type")?.startsWith(accept);
        if (isAnswer) return await read(response, silence);
        error = await this.#errorIn(response, asked.id);
        after = Number(response.headers.get("retry-after")) * 1_000 || 0;
      } catch (cause) {
        silence.end();
        asked.signal?.throwIfAborted();
        const message = `no machine answers at ${this.#addresses.join(" or ")}`;
        error = new ColossalError("unreachable", message, { id: asked.id, cause });
      }
      silence.end();
      if (!passes(error.code)) throw error;
      // Of many requests that fail together, one goes to the next address, and the others follow.
      if (this.#turn === turn) this.#turn += 1;
      await pauses.next(error, after);
    }
  }

  async #errorIn(response: Response, id: string | undefined): Promise<ColossalError> {
    const problem: Partial<Problem> | null = await response.json().catch(() => null);
    if (problem?.error?.code) return new ColossalError(problem.error.code, problem.error.message, { id });
    // Something stands before the cluster. If it can't reach that, it may soon.
    const code = response.status >= 500 ? "unreachable" : "not_colossal";
    const message = `no Colossal answers at ${this.#address()}, but something with status ${response.status}`;
    return new ColossalError(code, message, { id });
  }

  #address(): string {
    return this.#addresses[this.#turn % this.#addresses.length] ?? "";
  }

  #request({ method, body, id }: Asked, accept: string): RequestInit {
    const headers = new Headers({ accept, authorization: `Bearer ${this.#key}` });
    if (id !== undefined) headers.set("idempotency-key", id);
    // Whoever follows a redirect may lose what they send.
    const request: RequestInit = { method, headers, redirect: "manual" };
    if (body === undefined) return request;
    headers.set("content-type", "application/json");
    return { ...request, body: JSON.stringify(body) };
  }
}

function pathOf({ path, query = {} }: Asked): string {
  const parameters = new URLSearchParams();
  for (const [name, value] of Object.entries(query)) if (value !== undefined) parameters.set(name, `${value}`);
  return parameters.size > 0 ? `${path}?${parameters}` : path;
}

/** Longer and longer waits between tries, each a little different, so that not all clients come back at once. */
export class Pauses {
  readonly #signal: AbortSignal | undefined;
  readonly #end = Date.now() + PATIENCE;
  #count = 0;

  constructor(signal: AbortSignal | undefined) {
    this.#signal = signal;
  }

  /** Waits, for so many milliseconds at least, or throws the error if nothing works for a minute. */
  async next(error: ColossalError, least = 0) {
    if (Date.now() + least >= this.#end) throw error;
    const pause = Math.min(100 * 2 ** this.#count, LONGEST_PAUSE) * (0.5 + Math.random() / 2);
    this.#count += 1;
    await sleep(Math.max(pause, least), this.#signal);
  }
}

/** Ends a request of which nothing comes for too long. */
class Silence {
  readonly signal: AbortSignal;
  readonly #stop = new AbortController();
  #timer: ReturnType<typeof setTimeout> | undefined;

  constructor(signal: AbortSignal | undefined) {
    this.signal = signal ? AbortSignal.any([signal, this.#stop.signal]) : this.#stop.signal;
    this.begin();
  }

  begin() {
    this.end();
    this.#timer = setTimeout(() => this.#stop.abort(new Error("it says nothing")), SILENCE);
  }

  end() {
    clearTimeout(this.#timer);
  }
}

async function* heard(body: ReadableStream<Uint8Array> | null, silence: Silence): AsyncGenerator<ServerEvent> {
  try {
    if (body) yield* eventsOf(body, () => silence.begin());
  } finally {
    silence.end();
  }
}

function sleep(time: number, signal: AbortSignal | undefined): Promise<void> {
  return new Promise((resolve, reject) => {
    signal?.throwIfAborted();
    const stop = () => {
      clearTimeout(timer);
      reject(signal?.reason);
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", stop);
      resolve();
    }, time);
    signal?.addEventListener("abort", stop, { once: true });
  });
}

/** What a cluster says of an error. */
export interface Problem {
  error: { code: ErrorCode; message: string };
}

/** The start of all addresses, which has nothing secret in it. */
function originOf(address: string): string {
  const url = URL.canParse(address) ? new URL(address) : undefined;
  if (!url || !/^https?:$/.test(url.protocol) || url.username || url.password || url.search || url.hash) {
    throw new TypeError("a cluster's address is like https://colossal.example, with no name, password or ? in it");
  }
  return url.href.replace(/\/$/, "");
}

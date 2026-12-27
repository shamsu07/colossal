// The client for apps around the agents: what "colossal/client" has. It needs nothing but `fetch`.
import type { Agent } from "./agent.ts";
import { type Changing, type MessageOf, part, type Reading, RemoteAgent, type ReplyOf } from "./client/agent.ts";
import { newId } from "./client/id.ts";
import type { AgentView, Decision, Need, Question } from "./client/views.ts";
import { Wire } from "./client/wire.ts";

export type { Agent } from "./agent.ts";
export type { Changing, Part, Reading, RemoteAgent } from "./client/agent.ts";
export { ColossalError, type ErrorCode, type FailedWhy } from "./client/errors.ts";
export { newId } from "./client/id.ts";
export type { AgentDetail, AgentView, Decision, Dollars, Held, Need, Question, Wait } from "./client/views.ts";

/**
 * Makes a client for a cluster. Any machine of it answers, so one address is enough, and with several the client
 * goes to the next one when a machine is gone.
 *
 * Whoever has the key can do all that its owner may, so keep it on your server and out of a browser. A key for
 * an app needs the rights `read` and `write`, `operate` to agree to calls and to hold agents, and `build` to end them.
 */
export function connect({ address, key }: { address: string | string[]; key: string }): Colossal {
  return new Colossal(new Wire([address].flat(), key));
}

/** A cluster, or a place in it. */
export class Colossal {
  readonly #wire: Wire;
  readonly #place: string | undefined;

  constructor(wire: Wire, place?: string) {
    this.#wire = wire;
    this.#place = place;
  }

  /** The same inside of a boundary or an agent, as in `support/eu` or `support/@anna`, seen from the key's home. */
  in(place: string): Colossal {
    return new Colossal(this.#wire, place);
  }

  /**
   * An agent by its name. If you say which `program` it runs, it is made with its first message. Its type gives
   * messages and replies theirs:
   *
   *     import type support from "../agents/support.ts";
   *     colossal.agent<typeof support>("anna", { program: "support" });
   */
  agent<Program extends Agent<unknown, unknown>>(
    name: string,
    { program }: { program?: string } = {},
  ): RemoteAgent<MessageOf<Program>, ReplyOf<Program>> {
    return new RemoteAgent(this.#wire, { name, place: this.#place, program });
  }

  /** The agents here, in no particular order. */
  agents({ signal }: Reading = {}): AsyncGenerator<AgentView> {
    return this.#wire.items({ method: "GET", path: "/v1/agents", query: { in: this.#place }, signal });
  }

  /** What goes on only when a person does something, also in all boundaries inside. */
  stuck({ signal }: Reading = {}): AsyncGenerator<Need> {
    return this.#wire.items({ method: "GET", path: "/v1/stuck", query: { in: this.#place }, signal });
  }

  /** All of a question, by the name that `look` and `stuck` give it. */
  question(question: string, { signal }: Reading = {}): Promise<Question> {
    return this.#wire.json({ method: "GET", path: `/v1/questions/${part(question)}`, signal });
  }

  /** Answers a question. The agent gets the answer as the value that it is. */
  answer(question: string, answer: unknown, changing?: Changing): Promise<void> {
    return this.#change(`/v1/questions/${part(question)}`, { text: answer ?? null }, changing);
  }

  /** Lets a call go out within the next hour, just as it was shown. */
  agree({ call, request }: Pick<Decision, "call" | "request">, changing?: Changing): Promise<void> {
    return this.#change(`/v1/calls/${part(call)}/agree`, { request }, changing);
  }

  /** Keeps a call from going out. The agent hears that a person said no. */
  refuse({ call, request }: Pick<Decision, "call" | "request">, changing?: Changing): Promise<void> {
    return this.#change(`/v1/calls/${part(call)}/refuse`, { request }, changing);
  }

  async #change(path: string, body: unknown, { id = newId(), signal }: Changing = {}) {
    await this.#wire.json({ method: "POST", path, body, id, signal });
  }
}

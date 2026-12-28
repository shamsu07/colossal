// What one sees of agents, in the words of docs/http.md, which says more about each field.
import type { FailedWhy } from "./errors.ts";

/** Dollars as text, so that nothing is lost in rounding. */
export type Dollars = string;

/** Why an agent takes no steps until someone resumes it. */
export type Held = "by_person" | "failed_turns" | "crashed" | "diverged";

/** An agent in a list. */
export interface AgentView {
  name: string;
  /** The boundary or the agent that it is in, if that isn't the place where you look. */
  in?: string;
  program: string;
  state: "idle" | "running" | "waiting" | "held" | "stopped" | "ended";
  held?: Held;
  /** The number of its last turn. */
  turn: number;
  /** Messages that wait for the next turn. */
  inbox: number;
  /** Failed turns in a row. */
  failed_turns: number;
  /** Its living helpers, and theirs. */
  agents: number;
  bytes: number;
  spent: { day: Dollars; month: Dollars; all: Dollars; set_aside: Dollars };
  limits: { day?: Dollars; month?: Dollars; all?: Dollars; agents?: number; bytes?: number; steps?: number };
}

/** An agent, what it waits for, and why it does nothing. */
export interface AgentDetail extends AgentView {
  /** In sentences for people, the most important first. */
  because: string[];
  waits: Wait[];
  /** The calls of the open turn that didn't go out. */
  refused: { tag: string; reason: string }[];
  /** A turn that failed lately. */
  last_failed?: { turn: number; why: FailedWhy; reason: string };
}

/** Something that an agent waits for, until a time in milliseconds since 1970 at most. */
export type Wait = { tag: string; until: number } & (
  | { for: "message" | "timer" }
  /** A person's. If `cut` is there, `text` is only the start of a long question, and `question` gets all of it. */
  | { for: "answer"; question: string; text: unknown; cut?: true }
  | {
      for: "call";
      call: string;
      tool: string;
      address: string;
      stage: "asking" | "ready" | "sent" | "paused" | "unknown";
      attempts: number;
    }
);

/** Where something is that needs a person. */
interface Stuck {
  agent: string;
  /** The boundary or the agent that it is in, if that isn't the place where you look. */
  in?: string;
}

/** An agent asks a person this. */
export interface Question extends Stuck {
  needs: "answer";
  question: string;
  text: unknown;
  until: number;
}

/** An agent wants to send this request, and a person has to agree first. */
export interface Decision extends Stuck {
  needs: "decide";
  call: string;
  /** The hash of all that is shown here. Whoever agrees agrees to this and nothing else. */
  request: string;
  tool: string;
  method?: string;
  address: string;
  headers: [string, string][];
  body: string;
  /** The most that it can cost. */
  most: Dollars;
  until: number;
}

/** What goes on only when a person does something. */
export type Need =
  | Question
  | Decision
  /** Nobody knows whether this call happened. Someone has to find out, and to say so on the command line. */
  | (Stuck & { needs: "settle"; call: string; tool: string; address: string; most: Dollars; since: number })
  | (Stuck & { needs: "resume"; held: Held });

// The one kind of error that the client throws, but for what a caller's own signal says.

/** What went wrong. `docs/http.md` says more about those that the cluster says. A newer one may say others. */
export type ErrorCode =
  // The client says these.
  | "unreachable"
  | "not_colossal"
  // Nobody replies to the message.
  | "failed"
  | "put_aside"
  | "deleted"
  // The cluster can't do it now.
  | "ask_again"
  | "broken"
  | "busy"
  | "full"
  | "too_many"
  | "too_slow"
  // It never will, as things are.
  | "bad_name"
  | "bad_request"
  | "denied"
  | "held"
  | "name_meets"
  | "no_agent"
  | "no_boundary"
  | "no_call"
  | "no_program"
  | "no_request"
  | "no_room"
  | "no_value"
  | "not_held"
  | "other_request"
  | "private"
  | "request_expired"
  | "request_reused"
  | "too_large"
  | "too_many_agents"
  | "wrong_state";

/** Why a turn failed: `docs/http.md` has them at "Messages and replies". */
export type FailedWhy = "threw" | "broke" | "ended" | "outdated" | "other_engine";

const passing: ReadonlySet<string> = new Set<ErrorCode>([
  "unreachable",
  "ask_again",
  "broken",
  "busy",
  "too_many",
  "too_slow",
]);

/** Whether it is likely to pass within seconds, so that the client itself tries again. */
export const passes = (code: string) => passing.has(code);

interface More {
  id?: string | undefined;
  why?: FailedWhy;
  cause?: unknown;
}

/**
 * Says why something didn't work. The client has tried again for a minute where that can help.
 *
 * If `canRetry` is true, the same may work later. It may also have been done already, so do it again with the
 * `id` of this error, and it isn't done twice. Otherwise it fails again until something else changes.
 */
export class ColossalError extends Error {
  override readonly name = "ColossalError";
  readonly code: ErrorCode;
  readonly canRetry: boolean;
  /** That of the message or the change, good for an hour. What only reads has none. */
  readonly id: string | undefined;
  /** Why the turn failed, if the code is `failed`. */
  readonly why: FailedWhy | undefined;

  constructor(code: ErrorCode, message: string, { id, why, cause }: More = {}) {
    super(message, { cause });
    this.code = code;
    this.canRetry = passes(code) || code === "full";
    this.id = id;
    this.why = why;
  }
}

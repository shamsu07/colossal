// Finding out why something came to nothing.
import type { Reason } from "./builtin.ts";

const reasons: ReadonlySet<unknown> = new Set<Reason>([
  "failed",
  "unknown",
  "timedOut",
  "noMoney",
  "refused",
  "tooLarge",
  "unreadable",
]);

/**
 * Says why a call, a question or a wait came to nothing, or undefined if the error is about something else.
 *
 * - `refused`: no tool of the agent allows the call. The message says why.
 * - `noMoney`: it could have cost more than is left. The message says at which level.
 * - `unknown`: it went out, and nobody knows whether it happened. To repeat it may do the thing twice.
 * - `timedOut`: nothing came before the deadline.
 * - `tooLarge`, `unreadable`: there was an answer, but not one that could be handed on.
 * - `failed`: it didn't happen.
 *
 * `fetch` and frameworks wrap the error in their own, so this looks inside.
 */
export function reasonOf(error: unknown): Reason | undefined {
  let reason: Reason | undefined;
  const seen = new Set<unknown>();
  let inner = error;
  while (inner instanceof Error && !seen.has(inner)) {
    seen.add(inner);
    if ("code" in inner && reasons.has(inner.code)) reason = inner.code as Reason;
    // The AI SDK keeps the error of its last try there.
    inner = inner.cause ?? ("lastError" in inner ? inner.lastError : undefined);
  }
  return reason;
}

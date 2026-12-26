// What the program waits for. A wait is an effect with a tag, and ends with an event that has the same kind
// and tag. A number is the adapter's own tag, and such a wait ends with the turn. A name is the program's,
// and its wait outlives the turn: its end then begins a later one.
import { emit } from "./effects.js";

const open = new Map();
let last = 0;

const key = (kind, tag) => `${kind} ${JSON.stringify(tag)}`;

export const nextTag = () => ++last;

/// Promises what the event says of the end, or an error whose `code` says why there is none.
export function wait(kind, what, { name, signal } = {}) {
  signal?.throwIfAborted();
  const tag = name === undefined ? nextTag() : String(name).toWellFormed();
  const id = key(kind, tag);
  if (open.has(id)) throw new Error(`the turn waits for ${id} already`);
  emit({ [kind]: { tag, ...what } });
  return new Promise((resolve, reject) => {
    open.set(id, { kind, tag, resolve, reject });
    signal?.addEventListener("abort", () => {
      if (!open.delete(id)) return;
      emit({ cancel: { [kind]: tag } });
      reject(signal.reason);
    });
  });
}

export const isWaiting = () => open.size > 0;

export function endWait(kind, { tag, error, code, ...end }) {
  const id = key(kind, tag);
  const waiting = open.get(id);
  // The end of a cancelled wait may already have been on its way.
  if (!waiting) return;
  open.delete(id);
  if (error === undefined) waiting.resolve(end);
  else waiting.reject(Object.assign(new Error(error), { code }));
}

/// Nobody is there to hear of them once the turn has ended.
export function dropWaits() {
  for (const { kind, tag } of open.values()) if (typeof tag === "number") emit({ cancel: { [kind]: tag } });
  open.clear();
}

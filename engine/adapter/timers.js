// Timers. The clock stands still during a step, so a timer waits for a later one, unless it has no time
// to wait at all: that one runs in the same step, once nothing else can.
import { AsyncResource } from "./async-context.js";
import { emit } from "./effects.js";
import { nextTag } from "./waits.js";

const timers = new Map();
let last = 0;
/// The one timer that the host has: the time of the first of these.
let emitted;

/// As in Node, code may tell a timer not to keep the program alive. Here that changes nothing.
class Timeout {
  constructor(id) {
    this.id = id;
  }
  ref() {
    return this;
  }
  unref() {
    return this;
  }
  hasRef() {
    return true;
  }
  [Symbol.toPrimitive]() {
    return this.id;
  }
}

function set(callback, delay, every, args) {
  if (typeof callback !== "function") throw new TypeError("a timer needs a function");
  const id = ++last;
  const run = AsyncResource.bind(() => callback(...args));
  timers.set(id, { id, at: Date.now() + delay, every, run });
  return new Timeout(id);
}

/// Like Node, reads anything that isn't a positive number as 1 ms.
const milliseconds = (delay) => (Number(delay) >= 1 ? Math.min(Math.trunc(delay), 2 ** 31 - 1) : 1);

globalThis.setTimeout = (callback, delay, ...args) => {
  const wait = milliseconds(delay);
  return set(callback, wait === 1 ? 0 : wait, undefined, args);
};
globalThis.setImmediate = (callback, ...args) => set(callback, 0, undefined, args);
globalThis.setInterval = (callback, delay, ...args) => {
  const every = milliseconds(delay);
  return set(callback, every, every, args);
};
globalThis.clearTimeout = (timer) => {
  timers.delete(timer instanceof Timeout ? timer.id : Number(timer));
};
globalThis.clearInterval = globalThis.clearTimeout;
globalThis.clearImmediate = globalThis.clearTimeout;

export const isTimerSet = () => timers.size > 0;

function next() {
  let first;
  for (const timer of timers.values()) if (!first || timer.at < first.at) first = timer;
  return first;
}

/// Runs the first timer whose time has come, and says whether there was one.
export function runDueTimer() {
  const timer = next();
  if (!timer || timer.at > Date.now()) return false;
  if (timer.every) timer.at = Date.now() + timer.every;
  else timers.delete(timer.id);
  timer.run();
  return true;
}

/// Tells the host when to wake the program next, if that changed.
export function emitTimer() {
  const at = next()?.at;
  if (at === emitted?.at) return;
  dropTimer();
  if (at === undefined) return;
  emitted = { tag: nextTag(), at };
  emit({ timer: emitted });
}

export function dropTimer() {
  if (emitted) emit({ cancel: { timer: emitted.tag } });
  emitted = undefined;
}

/// The host's timer has rung. Says whether it was this one.
export function takeTimer(tag) {
  if (emitted?.tag !== tag) return false;
  emitted = undefined;
  return true;
}

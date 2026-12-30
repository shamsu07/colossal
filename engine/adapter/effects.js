// What the program asked for in this step, in the order in which it asked. Each effect is written down as
// JSON at once, so what the program does to a value later doesn't change what it asked for.
import { host } from "./host.js";

/// The kernel takes no more from one step.
const MOST = 8 << 20;

let effects = [];
let bytes = 0;

export const emit = (effect) => emitText(JSON.stringify(effect));

export function emitText(text) {
  makeRoom(text);
  effects.push(text);
}

/// Counts a text in what the step says to the kernel, or throws if that gets too much.
export function makeRoom(text) {
  // A character takes 3 bytes at most, and to count them takes time.
  const more = text.length > 4096 ? host.encode(text).length : 3 * text.length;
  // What is small always has room, since the adapter's own effects may not fail.
  if (bytes + more > MOST && more > 300) {
    throw new RangeError("a step can say 8 MB at most, with all its requests, messages, writes and its result");
  }
  bytes += more;
}

export function takeEffects() {
  const taken = effects;
  effects = [];
  bytes = 0;
  return `[${taken.join(",")}]`;
}

/// Numbers in effects are whole. Whatever else a program writes there would end it without a word.
export function whole(number, what) {
  if (!Number.isSafeInteger(number) || number < 0) throw new RangeError(`${what} has to be a whole number`);
  return number;
}

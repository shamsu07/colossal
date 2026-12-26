// What only an agent can do, as the kernel has it. Our library makes something nicer of it.
import { emit, whole } from "./effects.js";
import { wait } from "./waits.js";

/// As JSON has it, which knows no undefined.
const message = (value) => (value === undefined ? null : value);

/// Asks a person, and promises what they say.
export const ask = async (question, { deadline, room = 65536, ...more }) => {
  const terms = { deadline: whole(deadline, "a deadline"), room: whole(room, "the room for an answer") };
  return (await wait("ask", { question: message(question), ...terms }, more)).body;
};

/// Promises the agent's next message, which else would begin a turn of its own. One at a time.
export const receive = async ({ deadline, ...more }) =>
  wait("receive", { deadline: whole(deadline, "a deadline") }, more);

/// Unlike `setTimeout`, it outlives the turn.
export const timer = async (name, at) => {
  await wait("timer", { at: whole(at, "a timer's time") }, { name: String(name) });
};

/// Stops waiting for something with a name, also from an earlier turn, as in `cancel({ call: "model" })`.
export function cancel(waiting) {
  const [[kind, name]] = Object.entries(waiting);
  if (!["call", "ask", "receive", "timer"].includes(kind)) throw new TypeError(`nobody waits for a ${kind}`);
  emit({ cancel: { [kind]: String(name).toWellFormed() } });
}

/// `to` is the id of an agent, or the name of a helper of one's own.
export function send(to, body) {
  emit({ send: { to: String(to).toWellFormed(), message: message(body) } });
}

/// Makes a helper that ends with this agent. Without a program, it runs the same one.
export function make(name, body, { program, within } = {}) {
  emit({ make: { name: String(name).toWellFormed(), program, message: message(body), within } });
}

/// Ends a helper, or without a name the agent itself.
export function end(name) {
  emit({ end: { name: name === undefined ? undefined : String(name).toWellFormed() } });
}

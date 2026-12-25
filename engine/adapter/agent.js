// The program's own functions, which get what begins a turn.
import { fail, finish } from "./ending.js";
import { limits } from "./limits.js";
import { openState } from "./state.js";

let onMessage;
let onEvent;
let context;

/// The first function gets the messages that begin a turn. The second gets, as it is, every other event that
/// nothing in the program waits for.
export function agent(message, event) {
  onMessage = message;
  onEvent = event;
  return message;
}

export function startTurn({ values, lists, complete, ...turn }, event) {
  if (!onMessage) return fail("the program never called agent()");
  context = { state: openState(values, lists, complete), limits, turn };
  const { message } = event;
  if (message && "body" in message) {
    return Promise.try(onMessage, message.body, { ...context, from: message.from }).then(finish, fail);
  }
  // The program that waited for a number is gone, with its turn.
  const isForNobody = Object.values(event).some(({ tag }) => typeof tag === "number");
  return isForNobody ? finish() : hear(event).then(finish, fail);
}

/// Something came back from what the open turn did.
export function goOnWith(event) {
  hear(event).catch(fail);
}

async function hear(event) {
  return onEvent?.(event, context);
}

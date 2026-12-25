// The program's own function, which gets the message that starts a turn.
import { fail, finish } from "./ending.js";
import { limits } from "./limits.js";
import { openState } from "./state.js";

let main;

export function agent(handler) {
  main = handler;
  return handler;
}

export function startTurn({ body, values, lists }) {
  if (!main) return fail("the program never called agent()");
  const state = openState(values, lists);
  return Promise.try(main, body, { state, limits }).then(finish, fail);
}

// One step: takes in an event, lets the program run until it waits, and says what the step came to.
//
// The engine calls `host.step` with the event's text, runs all jobs, and calls it again without one
// until it returns the outcome. engine/README.md describes both texts.
import { startTurn } from "./agent.js";
import { takeAnswer, isCallOpen } from "./calls.js";
import { takeEffects } from "./effects.js";
import { ending, fail } from "./ending.js";
import { host } from "./host.js";
import { setLeft, takeShown } from "./limits.js";
import { emitTimer, isTimerSet, runDueTimer, takeTimer } from "./timers.js";

// As in Node, a rejection that nobody handles ends the program.
const rejections = new Map();
host.onRejection = (promise, reason, isHandled) => {
  if (isHandled) rejections.delete(promise);
  else rejections.set(promise, reason);
};

function takeEvent({ left, message, answer }) {
  setLeft(left);
  if (message) startTurn(message);
  else if (answer) takeAnswer(answer);
  else takeTimer();
}

/// Says whether something ran.
function goOn() {
  for (const reason of rejections.values()) fail(reason);
  rejections.clear();
  if (ending()) return false;
  try {
    return runDueTimer();
  } catch (error) {
    fail(error);
    return false;
  }
}

function outcome() {
  if (!ending()) {
    if (isCallOpen() || isTimerSet()) emitTimer();
    else fail("the program waits, but for nothing that it asked for");
  }
  return { ...(ending() ?? { status: "open" }), effects: takeEffects(), shown: takeShown() };
}

host.step = (text) => {
  if (text !== undefined) takeEvent(JSON.parse(text));
  else if (!goOn()) return JSON.stringify(outcome());
  return undefined;
};

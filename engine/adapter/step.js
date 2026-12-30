// One step: takes in an event, lets the program run until it waits, and says what the step came to.
//
// The engine calls `host.step` with the event's text, runs all jobs, and calls it again without one
// until it returns the outcome. engine/README.md describes both texts.
import { goOnWith, startTurn } from "./agent.js";
import { takeEffects } from "./effects.js";
import { ending, fail } from "./ending.js";
import { host } from "./host.js";
import { setLeft, takeShown, watchTime } from "./limits.js";
import { dropTimer, emitTimer, isTimerSet, runDueTimer, takeTimer } from "./timers.js";
import { dropWaits, endWait, isWaiting } from "./waits.js";

// As in Node, a rejection that nobody handles ends the program.
const rejections = new Map();
host.onRejection = (promise, reason, isHandled) => {
  if (isHandled) rejections.delete(promise);
  else rejections.set(promise, reason);
};

function takeEvent({ left, turn, ...event }) {
  setLeft(left);
  if (turn) return startTurn(turn, event);
  if (event.returned) return goOnWith(event);
  const [[kind, end]] = Object.entries(event);
  return kind === "timer" && takeTimer(end.tag) ? undefined : endWait(kind, end);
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
    if (isWaiting() || isTimerSet()) emitTimer();
    else fail("the program waits, but for nothing that it asked for");
  }
  if (ending()) {
    dropTimer();
    dropWaits();
  }
  const shown = JSON.stringify(takeShown());
  const more = shown === undefined ? "" : `,"shown":${shown}`;
  return `{${ending() ?? '"status":"open"'},"effects":${takeEffects()}${more}}`;
}

host.step = (text) => {
  if (text === undefined) return goOn() ? undefined : outcome();
  try {
    takeEvent(JSON.parse(text));
    // After the event, so that an answer that is there counts.
    watchTime();
  } catch (error) {
    // Such as a message that nests too deep. It is of no use to any other turn either.
    fail(error);
  }
  return undefined;
};

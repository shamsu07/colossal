// What is left of the agent's limits. The kernel can't work this out again when a turn is run again, so
// it saves what it handed in, and the step says whether the program looked.
import "./abort.js";

let left;
let wasShown = false;
/// The time that the turn had when it began.
let whole;
let controller;

export const limits = {
  left() {
    wasShown = true;
    return { ...left };
  },
  /// Aborts once half of the turn's time is spent.
  get signal() {
    if (!controller) {
      controller = new AbortController();
      watchTime();
    }
    return controller.signal;
  },
};

export function setLeft(now) {
  left = now;
  whole ??= now.time;
}

/// Tells whoever has the signal. That is a look at the time in each step from then on.
export function watchTime() {
  if (!controller) return;
  wasShown = true;
  if (left.time <= whole / 2) {
    controller.abort(new DOMException("half of the turn's processor time is spent", "TimeoutError"));
  }
}

export function takeShown() {
  const shown = wasShown ? { left } : undefined;
  wasShown = false;
  return shown;
}

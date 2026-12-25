// What is left of the agent's limits. The kernel can't work this out again when a turn is run again, so
// it saves what it handed in, and the step says whether the program looked.
let left;
let wasShown = false;

export const limits = {
  left() {
    wasShown = true;
    return { ...left };
  },
};

export function setLeft(now) {
  left = now;
}

export function takeShown() {
  const shown = wasShown ? { left } : undefined;
  wasShown = false;
  return shown;
}

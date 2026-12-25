// What the program asked for in this step, in the order in which it asked.
let effects = [];

export function emit(effect) {
  effects.push(effect);
}

export function takeEffects() {
  const taken = effects;
  effects = [];
  return taken;
}

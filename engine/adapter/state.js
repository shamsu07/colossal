// The agent's named state as it was when the turn began, plus what the turn wrote.
import { emit } from "./effects.js";
import { host } from "./host.js";

const read = (what) => {
  const text = host.read(JSON.stringify(what));
  return text === undefined ? undefined : JSON.parse(text);
};

/// Small values and the lists' lengths come along with the message. The host is asked for the rest.
export function openState(values = {}, lengths = {}) {
  const known = new Map(Object.entries(values).map(([name, value]) => [name, JSON.stringify(value)]));
  const lists = new Map();
  return {
    get(name) {
      if (!known.has(name)) known.set(name, JSON.stringify(read({ value: name })));
      const text = known.get(name);
      return text === undefined ? undefined : JSON.parse(text);
    },
    set(name, value) {
      known.set(name, JSON.stringify(value));
      emit({ set: { name, value } });
    },
    delete(name) {
      known.set(name, undefined);
      emit({ delete: { name } });
    },
    list(name) {
      if (!lists.has(name)) lists.set(name, openList(name, lengths[name] ?? 0));
      return lists.get(name);
    },
  };
}

function openList(name, saved) {
  let from = 0;
  const added = [];
  return {
    get length() {
      return saved - from + added.length;
    },
    all() {
      const old = from < saved ? read({ list: { name, from, to: saved } }) : [];
      return [...old, ...structuredClone(added)];
    },
    append(...items) {
      added.push(...structuredClone(items));
      emit({ append: { name, items } });
    },
    /// Cuts this many items off the front.
    cut(count) {
      const old = Math.min(count, saved - from);
      from += old;
      added.splice(0, count - old);
      emit({ cut: { name, count } });
    },
  };
}

// The agent's named state as it was when the turn began, plus what the turn wrote. All of it is kept as
// JSON, so that the program sees now what a later turn will.
import { emitText, whole } from "./effects.js";
import { host } from "./host.js";

/// Small values and the lists' lengths come along with the turn. If those aren't all, the host is asked for
/// any other.
export function openState(values, lengths, isComplete) {
  const known = new Map(Object.entries(values).map(([name, value]) => [name, JSON.stringify(value)]));
  const saved = new Map(Object.entries(lengths));
  const lists = new Map();
  const ask = (what) => (isComplete ? undefined : host.read(JSON.stringify(what)));

  function get(name) {
    name = plain(name);
    if (!known.has(name)) known.set(name, ask({ value: name }));
    const text = known.get(name);
    return text === undefined ? undefined : JSON.parse(text);
  }

  /// As in JSON, what is undefined isn't there.
  function set(name, value) {
    name = plain(name);
    const text = JSON.stringify(value);
    const change = text === undefined ? "delete" : "set";
    emitText(`{"${change}":{"name":${JSON.stringify(name)}${text === undefined ? "" : `,"value":${text}`}}}`);
    known.set(name, text);
  }

  function list(name) {
    name = plain(name);
    if (!lists.has(name)) {
      lists.set(name, openList(name, saved.get(name) ?? Number(ask({ length: name }) ?? 0)));
    }
    return lists.get(name);
  }

  return { get, set, delete: (name) => set(name, undefined), list };
}

const plain = (name) => String(name).toWellFormed();

function openList(name, saved) {
  let from = 0;
  const added = [];
  return {
    get length() {
      return saved - from + added.length;
    },
    all() {
      const old = from < saved ? host.read(JSON.stringify({ list: { name, from, to: saved } })) : "[]";
      return [...JSON.parse(old), ...JSON.parse(`[${added.join(",")}]`)];
    },
    append(...items) {
      const texts = items.map((item) => JSON.stringify(item) ?? "null");
      emitText(`{"append":{"name":${JSON.stringify(name)},"items":[${texts.join(",")}]}}`);
      added.push(...texts);
    },
    /// Cuts this many items off the front.
    cut(count) {
      const old = Math.min(whole(count, "the number of items to cut"), saved - from);
      emitText(`{"cut":{"name":${JSON.stringify(name)},"count":${count}}}`);
      from += old;
      added.splice(0, count - old);
    },
  };
}

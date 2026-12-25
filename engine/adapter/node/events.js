// Node's EventEmitter.
export class EventEmitter {
  #listeners = new Map();
  #add(name, listener, callback, isFirst) {
    const list = this.#listeners.get(name) ?? [];
    const entry = { listener, callback };
    this.#listeners.set(name, isFirst ? [entry, ...list] : [...list, entry]);
    return this;
  }
  on(name, listener) {
    return this.#add(name, listener, listener, false);
  }
  prependListener(name, listener) {
    return this.#add(name, listener, listener, true);
  }
  once(name, listener) {
    const emitter = this;
    const callback = function (...args) {
      emitter.off(name, listener);
      return listener.apply(this, args);
    };
    return this.#add(name, listener, callback, false);
  }
  off(name, listener) {
    const list = this.#listeners.get(name) ?? [];
    const at = list.findLastIndex((entry) => entry.listener === listener);
    if (at >= 0) this.#listeners.set(name, list.toSpliced(at, 1));
    return this;
  }
  removeAllListeners(name) {
    if (name === undefined) this.#listeners.clear();
    else this.#listeners.delete(name);
    return this;
  }
  emit(name, ...args) {
    const list = this.#listeners.get(name) ?? [];
    if (name === "error" && !list.length) throw args[0];
    for (const { callback } of list) callback.apply(this, args);
    return list.length > 0;
  }
  listeners(name) {
    return (this.#listeners.get(name) ?? []).map(({ listener }) => listener);
  }
  listenerCount(name) {
    return this.listeners(name).length;
  }
  eventNames() {
    return [...this.#listeners.keys()].filter((name) => this.listenerCount(name));
  }
  setMaxListeners() {
    return this;
  }
}
EventEmitter.prototype.addListener = EventEmitter.prototype.on;
EventEmitter.prototype.removeListener = EventEmitter.prototype.off;
EventEmitter.EventEmitter = EventEmitter;

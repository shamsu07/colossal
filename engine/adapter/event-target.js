// The browser's Event and EventTarget, as far as programs without a page need them.
import { fail } from "./ending.js";

class Event {
  constructor(type, options) {
    this.type = String(type);
    this.cancelable = options?.cancelable ?? false;
    this.defaultPrevented = false;
    this.target = null;
  }
  preventDefault() {
    if (this.cancelable) this.defaultPrevented = true;
  }
}

class CustomEvent extends Event {
  constructor(type, options) {
    super(type, options);
    this.detail = options?.detail ?? null;
  }
}

class EventTarget {
  #listeners = [];
  addEventListener(type, listener, options) {
    const { once = false, signal } = typeof options === "object" && options ? options : {};
    if (!listener || signal?.aborted) return;
    if (this.#listeners.some((known) => known.type === type && known.listener === listener)) return;
    this.#listeners.push({ type, listener, once });
    signal?.addEventListener("abort", () => this.removeEventListener(type, listener));
  }
  removeEventListener(type, listener) {
    this.#listeners = this.#listeners.filter((known) => known.type !== type || known.listener !== listener);
  }
  dispatchEvent(event) {
    event.target = this;
    for (const known of this.#listeners.filter(({ type }) => type === event.type)) {
      if (!this.#listeners.includes(known)) continue;
      if (known.once) this.removeEventListener(known.type, known.listener);
      try {
        if (typeof known.listener === "function") known.listener.call(this, event);
        else known.listener.handleEvent(event);
      } catch (error) {
        fail(error);
      }
    }
    return !event.defaultPrevented;
  }
}

Object.assign(globalThis, { Event, CustomEvent, EventTarget });

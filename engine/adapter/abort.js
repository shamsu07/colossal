// AbortController and AbortSignal.
import "./event-target.js";
import "./timers.js";

let abort;

class AbortSignal extends EventTarget {
  #aborted = false;
  #reason;
  onabort = null;
  static {
    abort = (signal, reason = new DOMException("This operation was aborted", "AbortError")) => {
      if (signal.#aborted) return;
      signal.#aborted = true;
      signal.#reason = reason;
      const event = new Event("abort");
      signal.onabort?.(event);
      signal.dispatchEvent(event);
    };
  }
  get aborted() {
    return this.#aborted;
  }
  get reason() {
    return this.#reason;
  }
  throwIfAborted() {
    if (this.#aborted) throw this.#reason;
  }
  static abort(reason) {
    const signal = new AbortSignal();
    abort(signal, reason);
    return signal;
  }
  static timeout(milliseconds) {
    const signal = new AbortSignal();
    const reason = new DOMException("The operation was aborted due to timeout", "TimeoutError");
    setTimeout(() => abort(signal, reason), milliseconds);
    return signal;
  }
  static any(signals) {
    const any = new AbortSignal();
    for (const signal of signals) {
      if (signal.aborted) abort(any, signal.reason);
      else signal.addEventListener("abort", () => abort(any, signal.reason), { signal: any });
    }
    return any;
  }
}

class AbortController {
  signal = new AbortSignal();
  abort(reason) {
    abort(this.signal, reason);
  }
}

Object.assign(globalThis, { AbortSignal, AbortController });

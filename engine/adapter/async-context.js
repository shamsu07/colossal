// Node's AsyncLocalStorage. The engine hands one value on from each job to the jobs it causes, through
// `await` too. That value is a map from each storage to what it holds, and is never changed in place.
import { host } from "./host.js";

function inContext(context, callback) {
  const outer = host.asyncContext();
  host.setAsyncContext(context);
  try {
    return callback();
  } finally {
    host.setAsyncContext(outer);
  }
}

export class AsyncLocalStorage {
  getStore() {
    return host.asyncContext()?.get(this);
  }
  run(store, callback, ...args) {
    return inContext(this.#with(store), () => callback(...args));
  }
  exit(callback, ...args) {
    return this.run(undefined, callback, ...args);
  }
  enterWith(store) {
    host.setAsyncContext(this.#with(store));
  }
  disable() {
    this.enterWith(undefined);
  }
  #with(store) {
    return new Map(host.asyncContext()).set(this, store);
  }
  static bind(callback) {
    return AsyncResource.bind(callback);
  }
  static snapshot() {
    return AsyncResource.bind((callback, ...args) => callback(...args));
  }
}

export class AsyncResource {
  #context = host.asyncContext();
  runInAsyncScope(callback, self, ...args) {
    return inContext(this.#context, () => callback.apply(self, args));
  }
  static bind(callback) {
    const resource = new AsyncResource();
    return function (...args) {
      return resource.runInAsyncScope(callback, this, ...args);
    };
  }
}

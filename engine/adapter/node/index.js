// The Node modules that programs import. `process.getBuiltinModule` finds them, as in Node, and the
// bundler turns each import into that.
import { agent } from "../agent.js";
import { AsyncLocalStorage, AsyncResource } from "../async-context.js";
import * as kernel from "../kernel.js";
import { EventEmitter } from "./events.js";
import { fs, os, path, tty } from "./files.js";
import { process } from "./process.js";

const { setTimeout, clearTimeout, setInterval, clearInterval, setImmediate, clearImmediate } = globalThis;
const { randomUUID, getRandomValues } = crypto;

/// Many packages import what they use only elsewhere. So what isn't here can be imported, and names itself
/// when it is used.
function withMissing(name, parts = {}) {
  const refuse = (part) =>
    function () {
      throw new Error(`an agent has no ${name}.${part}, which needs an operating system`);
    };
  const missing = {};
  const get = (_, part) => {
    if (typeof part === "symbol" || part === "__esModule" || part === "then") return undefined;
    return (missing[part] ??= refuse(part));
  };
  return Object.assign(Object.create(new Proxy({}, { get })), parts);
}

/// SDKs derive their own from it while they load, and then call through `fetch`.
class Agent {}

const modules = {
  colossal: { agent, ...kernel },
  async_hooks: { AsyncLocalStorage, AsyncResource },
  crypto: { randomUUID, getRandomValues, webcrypto: crypto },
  events: EventEmitter,
  fs: withMissing("fs", fs),
  http: withMissing("http", { Agent }),
  https: withMissing("https", { Agent }),
  os: withMissing("os", os),
  path: withMissing("path", path),
  process,
  tty: withMissing("tty", tty),
  util: withMissing("util", { deprecate: (callback) => callback }),
  url: withMissing("url", { URL, URLSearchParams, fileURLToPath: (url) => decodeURIComponent(new URL(url).pathname) }),
  timers: { setTimeout, clearTimeout, setInterval, clearInterval, setImmediate, clearImmediate },
};

process.getBuiltinModule = (id) => {
  const name = id.replace(/^node:/, "");
  return (modules[name] ??= withMissing(name));
};

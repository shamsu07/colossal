// Node's `process`, of which little is left without an operating system.
import { host } from "../host.js";

const output = { isTTY: false, write: (text) => (host.log(String(text)), true) };

export const process = {
  env: { NODE_ENV: "production" },
  argv: [],
  versions: {},
  version: "",
  platform: "colossal",
  cwd: () => "/",
  nextTick: (callback, ...args) => queueMicrotask(() => callback(...args)),
  hrtime: { bigint: () => BigInt(Date.now()) * 1_000_000n },
  emitWarning: (warning) => console.warn(warning),
  stdout: output,
  stderr: output,
  on: () => process,
};
globalThis.process = process;

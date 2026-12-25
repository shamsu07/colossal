// The console writes to the host's log for the agent's author. It is no effect, and nothing is saved.
import { host } from "./host.js";

const show = (value) => {
  if (typeof value === "string") return value;
  if (value instanceof Error) return `${value}\n${value.stack}`;
  try {
    return JSON.stringify(value) ?? String(value);
  } catch {
    return String(value);
  }
};

const write = (...values) => host.log(values.map(show).join(" "));

globalThis.console = {
  log: write,
  info: write,
  warn: write,
  error: write,
  debug: write,
  trace: write,
};

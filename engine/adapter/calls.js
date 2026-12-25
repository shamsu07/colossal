// `fetch`. A request is an effect of the step, and its answer an event of a later one.
import { emit } from "./effects.js";
import "./http.js";

const open = new Map();
let last = 0;

globalThis.fetch = async (input, init) => {
  const request = new Request(input, init);
  const { url, method, signal } = request;
  signal.throwIfAborted();
  const headers = [...request.headers];
  const body = method === "GET" || method === "HEAD" ? undefined : await request.text();
  signal.throwIfAborted();
  const tag = ++last;
  emit({ call: { tag, method, url, headers, body } });
  return new Promise((resolve, reject) => {
    open.set(tag, { url, resolve, reject });
    signal.addEventListener("abort", () => {
      if (!open.delete(tag)) return;
      emit({ cancel: { tag } });
      reject(signal.reason);
    });
  });
};

export const isCallOpen = () => open.size > 0;

export function takeAnswer({ tag, error, status, headers, body }) {
  const waiting = open.get(tag);
  // The answer to a cancelled call may already have been on its way.
  if (!waiting) return;
  open.delete(tag);
  if (error === undefined) {
    waiting.resolve(new Response(body, { status, headers, url: waiting.url }));
  } else {
    waiting.reject(new TypeError("fetch failed", { cause: new Error(error) }));
  }
}

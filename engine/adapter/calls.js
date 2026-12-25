// `fetch`. A request is an effect of the step, and its answer an event of a later one.
import { whole } from "./effects.js";
import "./http.js";
import { wait } from "./waits.js";

/// How often a call may go out.
const SENDINGS = ["once", "keyed", "repeat"];

/// What code may say of a call beyond what `fetch` knows. The rest is as its tool has it.
function terms({ sending, room, deadline } = {}) {
  if (sending !== undefined && !SENDINGS.includes(sending)) {
    throw new TypeError(`a call goes out ${SENDINGS.join(", ")}, but not ${sending}`);
  }
  return {
    sending,
    room: room === undefined ? undefined : whole(room, "the room for an answer"),
    deadline: deadline === undefined ? undefined : whole(deadline, "a deadline"),
  };
}

globalThis.fetch = async (input, init) => {
  const request = new Request(input, init);
  const { method, signal } = request;
  // What comes after a # is for the program, and never leaves.
  const [url] = request.url.split("#");
  signal.throwIfAborted();
  const headers = [...request.headers];
  const content = method === "GET" || method === "HEAD" ? {} : await request.content();
  const call = { method, url, headers, ...content, ...terms(init?.colossal) };
  const answer = await wait("call", call, { name: init?.colossal?.name, signal }).catch((error) => {
    throw signal.aborted ? error : new TypeError("fetch failed", { cause: error });
  });
  const { body, bytes } = answer;
  return new Response(bytes ? Uint8Array.fromBase64(bytes) : body, { ...answer, url });
};

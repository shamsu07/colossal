// How the turn ended, once it has, as a part of the outcome's JSON. The first end counts.
import { makeRoom } from "./effects.js";

let how;

export const ending = () => how;

export function finish(result) {
  try {
    const text = JSON.stringify(result);
    makeRoom(text ?? "");
    how ??= `"status":"done"${text === undefined ? "" : `,"result":${text}`}`;
  } catch (error) {
    fail(error);
  }
}

export function fail(error) {
  let reason;
  try {
    reason = describe(error);
  } catch {
    reason = "the program threw something that can't be told";
  }
  // More than the kernel keeps of it.
  how ??= `"status":"failed","reason":${JSON.stringify(reason.slice(0, 4096).toWellFormed())}`;
}

function describe(error) {
  if (!(error instanceof Error)) return String(error);
  const cause = error.cause === undefined ? "" : `\ncaused by ${describe(error.cause)}`;
  return `${error}\n${error.stack ?? ""}${cause}`;
}

globalThis.reportError = fail;

// How the turn ended, once it has. The first end counts.
let how;

export const ending = () => how;

export function finish(result) {
  how ??= { status: "done", result };
}

export function fail(error) {
  how ??= { status: "failed", reason: describe(error) };
}

function describe(error) {
  if (!(error instanceof Error)) return String(error);
  const cause = error.cause === undefined ? "" : `\ncaused by ${describe(error.cause)}`;
  return `${error}\n${error.stack ?? ""}${cause}`;
}

globalThis.reportError = fail;

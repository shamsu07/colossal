// A small test runner. The tests run in the engine, as an agent, and all of their calls go to an echo.
import { agent } from "colossal";

const tests = [];

/// The events that nothing waited for.
export const heard = [];

export const test = (name, run) => tests.push({ name, run });

export function equal(is, should) {
  const [left, right] = [is, should].map((value) => JSON.stringify(value) ?? String(value));
  if (left !== right) throw new Error(`is ${left}, should be ${right}`);
}

export async function rejects(promise, name) {
  const error = await promise.then(
    () => undefined,
    (error) => error,
  );
  equal(error?.name, name);
  return error;
}

async function runAll(_, context) {
  const failed = [];
  for (const { name, run } of tests) {
    try {
      await run(context);
    } catch (error) {
      failed.push(`${name}: ${error}\n${error.stack}`);
    }
  }
  return { passed: tests.length - failed.length, failed };
}

agent(runAll, (event) => {
  heard.push(event);
});

import { ask, cancel, end, make, receive, send, timer } from "colossal";
import { equal, heard, rejects, test } from "./test.js";

const HOUR = 3_600_000;

test("a person's words and the next message come into the turn", async () => {
  equal(await ask({ cost: 840 }, { deadline: Date.now() + HOUR }), { cost: 840 });
  equal(await receive({ deadline: Date.now() + HOUR }), { from: { caller: "7" }, body: "and then?" });
});

test("a wait that comes to nothing says why", async () => {
  const error = await rejects(ask("quick?", { deadline: Date.now() + 5 }), "Error");
  equal(error.code, "timedOut");
  await rejects(ask("when?", {}), "RangeError");
});

test("a wait with a name ends in its turn if that is still open", async () => {
  const started = Date.now();
  await timer("nap", started + 70);
  equal(Date.now() - started, 70);
  const never = timer("never", started + HOUR);
  equal((await rejects(timer("never", started + HOUR), "Error")).message, 'the turn waits for timer "never" already');
  cancel({ timer: "never" });
  equal(await Promise.race([never, timer("soon", started + 100).then(() => "soon")]), "soon");
});

test("a message that comes back reaches the program although it waits for none", async () => {
  make("helper", { task: 1 }, { program: "researcher" });
  send("helper", undefined);
  end("helper");
  await timer("until it is back", Date.now() + 5);
  equal(heard, [{ returned: { to: "helper" } }]);
});

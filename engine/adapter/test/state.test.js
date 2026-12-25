import { equal, test } from "./test.js";

// The rig starts the turn with `small` and the length of `talk`, and keeps `large` until it is asked for.
test("values come along or are read, and the turn sees its own writes", ({ state }) => {
  equal([state.get("small"), state.get("large"), state.get("none")], [{ a: 1 }, ["é"], undefined]);
  const large = state.get("large");
  large.push("changed in place");
  equal(state.get("large"), ["é"]);
  state.set("large", large);
  equal(state.get("large"), ["é", "changed in place"]);
  state.delete("small");
  equal(state.get("small"), undefined);
});

test("a list shows what was saved and what the turn did to it", ({ state }) => {
  const talk = state.list("talk");
  equal([talk.length, talk.all()], [3, [1, 2, 3]]);
  talk.append(4, 5);
  talk.cut(1);
  equal([talk.length, state.list("talk").all()], [4, [2, 3, 4, 5]]);
  talk.cut(3);
  equal([talk.length, talk.all()], [1, [5]]);
  equal(state.list("new").all(), []);
});

test("the limits are shown when the program looks", ({ limits }) => {
  equal(typeof limits.left().cents, "number");
});

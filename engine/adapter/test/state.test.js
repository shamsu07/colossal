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
  equal([state.list("new").all(), state.list("constructor").length], [[], 0]);
});

test("a list is found even if the turn didn't come with its length", ({ state }) => {
  equal([state.list("untold").length, state.list("untold").all()], [1, [7]]);
});

test("the turn sees what it wrote as later ones will, whatever becomes of the value", ({ state }) => {
  const value = { at: new Date(0), gone: undefined };
  state.set("seen", value);
  state.list("seen").append(value);
  value.at = "changed in place";
  const saved = { at: "1970-01-01T00:00:00.000Z" };
  equal([state.get("seen"), state.list("seen").all()], [saved, [saved]]);
  state.set("seen", undefined);
  equal(state.get("seen"), undefined);
});

test("what no step may ask for is an error where it is asked", ({ state }) => {
  const errors = [() => state.list("talk").cut(-1), () => state.set("large", "é".repeat(5 << 20))].map((write) => {
    try {
      write();
    } catch ({ name }) {
      return name;
    }
  });
  equal([errors, state.get("large").length < 100], [["RangeError", "RangeError"], true]);
});

test("the limits are shown when the program looks", ({ limits }) => {
  equal(typeof limits.left().money, "number");
});

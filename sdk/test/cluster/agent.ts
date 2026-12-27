// The agent of the tests with a cluster. It writes down what it hears, so that they see what came twice.
import { agent, reasonOf } from "colossal";

interface Job {
  do: "say" | "think" | "ask" | "pay" | "make" | "fail";
  what: string;
}

export default agent(async ({ do: job, what }: Job, { state, ask, helpers }) => {
  state.list("heard").append(what);
  state.set("last", { job, what });
  switch (job) {
    case "say":
      return `you said: ${what}`;
    case "think": {
      const answer = await fetch("tool:claude/v1/messages", { method: "POST", body: '{"stream":true}' });
      return (await answer.text()).match(/(?<="text":")\d+/g)?.join("");
    }
    case "ask":
      return { answer: await ask({ title: what }, "1 hour") };
    case "pay":
      return await fetch("tool:bank/pay", { method: "POST", body: what }).then((paid) => paid.text(), reasonOf);
    case "make":
      return helpers.make("helper", { do: "say", what });
    case "fail":
      throw new Error(what);
  }
});

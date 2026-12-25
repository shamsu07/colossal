import "./keys.js";
import { agent } from "colossal";
import { ResearchManager } from "./source/examples/research-bot/manager.ts";

agent(async ({ question }) => {
  // It only prints its report.
  await new ResearchManager().run(question);
  return "printed";
});

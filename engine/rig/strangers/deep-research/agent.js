import "./keys.js";
import { agent } from "colossal";
import { deepResearch, writeFinalReport } from "./source/src/deep-research.ts";

agent(async ({ question, open }) => {
  const found = await deepResearch({ query: question, breadth: open, depth: open > 2 ? 1 : 3 });
  return writeFinalReport({ prompt: question, ...found });
});

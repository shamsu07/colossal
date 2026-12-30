import "./keys.js";
import { agent } from "colossal";
import {
  EFFORT_DEFAULTS,
  generateReport,
  generateResearchPlan,
  orchestrate,
  runWithKeys,
} from "./source/src/lib/research/index.ts";

const keys = { provider: "openai", providerKey: "tool:openai", firecrawlKey: "tool:firecrawl" };

agent(({ question }) =>
  runWithKeys(keys, async () => {
    const plan = await generateResearchPlan(question);
    return generateReport(await orchestrate({ query: question, plan, ...EFFORT_DEFAULTS.quick }));
  }),
);

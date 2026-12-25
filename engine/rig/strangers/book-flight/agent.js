import "./keys.js";
import { agent } from "colossal";
import { run } from "./source/demo/book-flight.ts";

agent(async () => {
  // It only prints what it booked.
  await run();
  return "printed";
});

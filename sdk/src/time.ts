// Times as people write them.

const units = { second: 1_000, minute: 60_000, hour: 3_600_000, day: 86_400_000, week: 604_800_000 };

type Unit = keyof typeof units;

/** Milliseconds, or a text such as `"3 days"`. */
export type Duration = number | `${number} ${Unit | `${Unit}s`}`;

/** When something happens: so long from now, or at a date. */
export type When = Duration | Date;

function milliseconds(duration: Duration): number {
  if (typeof duration === "number") return duration;
  const [, count, unit] = /^(\S+) (\w+?)s?$/.exec(duration) ?? [];
  const length = Object.hasOwn(units, unit ?? "") ? units[unit as Unit] : Number.NaN;
  const all = Number(count) * length;
  if (Number.isNaN(all)) throw new RangeError(`"${duration}" is no time. Write it as in "3 days" or "90 seconds".`);
  return all;
}

/** In whole milliseconds since 1970, as the kernel has times. */
export function momentOf(when: When): number {
  const moment = when instanceof Date ? when.getTime() : Date.now() + Math.ceil(milliseconds(when));
  if (Number.isNaN(moment)) throw new RangeError("this is no time, but a Date or a number that went wrong");
  return moment;
}

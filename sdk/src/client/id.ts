/**
 * Makes an id for a message or a change, good for an hour. However often something is sent under one id, it is
 * done once. The client makes one by itself. Make your own if your program may restart before it is through.
 */
export function newId(): string {
  // A UUID of version 7 begins with the time. The rest is random, as in one of version 4.
  const time = Date.now().toString(16).padStart(12, "0");
  return `${time.slice(0, 8)}-${time.slice(8)}-7${crypto.randomUUID().slice(15)}`;
}

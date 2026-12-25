// Random numbers. The host draws them from the step's seed.
import { host } from "./host.js";

const LARGEST = 65536;

function fill(array) {
  if (array.byteLength > LARGEST) throw new DOMException("too many bytes", "QuotaExceededError");
  host.random(new Uint8Array(array.buffer, array.byteOffset, array.byteLength));
  return array;
}

Math.random = () => {
  const [high, low] = fill(new Uint32Array(2));
  return ((high >>> 5) * 2 ** 26 + (low >>> 6)) / 2 ** 53;
};

const hex = (bytes) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");

globalThis.crypto = {
  getRandomValues: fill,
  randomUUID() {
    const bytes = fill(new Uint8Array(16));
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    return hex(bytes).replace(/^(.{8})(.{4})(.{4})(.{4})/, "$1-$2-$3-$4-");
  },
};

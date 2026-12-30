// TextEncoder, TextDecoder and their streams. The engine converts, since JavaScript is slow at it.
import { host } from "./host.js";
import "./streams.js";

class TextEncoder {
  encoding = "utf-8";
  encode(text = "") {
    return host.encode(String(text).toWellFormed());
  }
}

/// How many bytes at the end start a character that isn't complete.
function incomplete(bytes) {
  for (let back = 1; back <= Math.min(3, bytes.length); back++) {
    const byte = bytes[bytes.length - back];
    if (byte >= 0xc0) return back < (byte >= 0xf0 ? 4 : byte >= 0xe0 ? 3 : 2) ? back : 0;
    if (byte < 0x80) return 0;
  }
  return 0;
}

class TextDecoder {
  encoding = "utf-8";
  #rest = new Uint8Array();
  #started = false;
  constructor(label = "utf-8", { fatal = false } = {}) {
    if (!/^utf-?8$/i.test(label)) throw new RangeError(`there is no decoder for ${label}`);
    this.fatal = fatal;
  }
  decode(input = new Uint8Array(), { stream = false } = {}) {
    let bytes = ArrayBuffer.isView(input)
      ? new Uint8Array(input.buffer, input.byteOffset, input.byteLength)
      : new Uint8Array(input);
    if (this.#rest.length) bytes = join([this.#rest, bytes]);
    const end = bytes.length - (stream ? incomplete(bytes) : 0);
    this.#rest = bytes.slice(end);
    let text = host.decode(bytes.subarray(0, end));
    if (this.fatal && textOf(bytes.subarray(0, end)) === undefined) throw new TypeError("the bytes are not UTF-8");
    if (!this.#started && text.startsWith("\ufeff")) text = text.slice(1);
    this.#started = stream && (this.#started || end > 0);
    return text;
  }
}

const isSame = (left, right) => left.length === right.length && left.every((byte, at) => byte === right[at]);

/// The text that these bytes are in UTF-8, if they are one.
export function textOf(bytes) {
  const text = host.decode(bytes);
  return text.includes("\ufffd") && !isSame(host.encode(text), bytes) ? undefined : text;
}

export function join(chunks) {
  const all = new Uint8Array(chunks.reduce((length, chunk) => length + chunk.length, 0));
  let at = 0;
  for (const chunk of chunks) {
    all.set(chunk, at);
    at += chunk.length;
  }
  return all;
}

class TextEncoderStream extends TransformStream {
  constructor() {
    const encoder = new TextEncoder();
    super({ transform: (text, controller) => controller.enqueue(encoder.encode(text)) });
  }
}

class TextDecoderStream extends TransformStream {
  constructor(label, options) {
    const decoder = new TextDecoder(label, options);
    super({
      transform(bytes, controller) {
        const text = decoder.decode(bytes, { stream: true });
        if (text) controller.enqueue(text);
      },
      flush(controller) {
        const text = decoder.decode();
        if (text) controller.enqueue(text);
      },
    });
  }
}

Object.assign(globalThis, { TextEncoder, TextDecoder, TextEncoderStream, TextDecoderStream });

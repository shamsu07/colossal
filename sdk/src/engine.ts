// The engine, as it runs in a worker, in Node: it loads programs and takes steps. engine/README.md describes it.

/** What a program finds outside of itself. */
export interface Outside {
  time: number;
  random(bytes: Uint8Array): void;
  /** Reads the agent's state. Both are JSON. */
  read(what: string): string | undefined;
  log(line: string): void;
}

interface Exports {
  alloc(length: number): number;
  load(start: number, length: number): void;
  step(start: number, length: number): bigint;
  _initialize(): void;
}

const PAGE = 1 << 16;
/** What the engine takes before it runs, or a little more. It takes the rest as it needs it. */
const FIRST_PAGES = 18;

export class Program {
  readonly #memory: WebAssembly.Memory;
  readonly #engine: Exports;

  private constructor(memory: WebAssembly.Memory, engine: Exports) {
    this.#memory = memory;
    this.#engine = engine;
  }

  /** Runs the scripts, of which the adapter has to be the first. Throws what one of them throws. */
  static async load(engine: WebAssembly.Module, scripts: string[], outside: Outside): Promise<Program> {
    const program = await Program.#new(engine, FIRST_PAGES, outside);
    program.#engine._initialize();
    for (const script of scripts) program.#engine.load(...program.#put(script));
    return program;
  }

  /** Goes on from the memory of another program. */
  static async from(engine: WebAssembly.Module, memory: Uint8Array, outside: Outside): Promise<Program> {
    const program = await Program.#new(engine, memory.length / PAGE, outside);
    program.memory.set(memory);
    return program;
  }

  static async #new(engine: WebAssembly.Module, initial: number, outside: Outside): Promise<Program> {
    const memory = new WebAssembly.Memory({ initial, maximum: PAGE });
    const text = (start: number, length: number) =>
      new TextDecoder().decode(new Uint8Array(memory.buffer, start, length));
    const rt = {
      now: () => BigInt(outside.time),
      random: (start: number, length: number) => outside.random(new Uint8Array(memory.buffer, start, length)),
      read(start: number, length: number, out: number, room: number) {
        const found = outside.read(text(start, length));
        if (found === undefined) return -1;
        const bytes = new TextEncoder().encode(found);
        if (bytes.length <= room) new Uint8Array(memory.buffer).set(bytes, out);
        return bytes.length;
      },
      log: (start: number, length: number) => outside.log(text(start, length)),
      fail(start: number, length: number) {
        throw new Error(text(start, length));
      },
    };
    const { exports } = await WebAssembly.instantiate(engine, { env: { memory }, rt });
    return new Program(memory, exports as unknown as Exports);
  }

  get memory(): Uint8Array {
    return new Uint8Array(this.#memory.buffer);
  }

  /** Hands in an event, and returns what the step came to. */
  step(event: string): string {
    const packed = this.#engine.step(...this.#put(event));
    const [start, length] = [Number(packed >> 32n), Number(packed & 0xffffffffn)];
    return new TextDecoder().decode(this.memory.subarray(start, start + length));
  }

  #put(text: string): [number, number] {
    const bytes = new TextEncoder().encode(text);
    const start = this.#engine.alloc(bytes.length);
    this.memory.set(bytes, start);
    return [start, bytes.length];
  }
}

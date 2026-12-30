// What the engine's C code offers, taken out of the program's sight.
export const { host } = globalThis;
delete globalThis.host;

// Browsers and Node each have a name of their own for the global object.
globalThis.self = globalThis;
globalThis.global = globalThis;

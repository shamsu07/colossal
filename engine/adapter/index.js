// The adapter: what programs expect of a browser or of Node, on top of the engine's few functions.
// It is loaded into the engine before any program.
import "./host.js";
import "./console.js";
import "./random.js";
import "./calls.js";
import "./node/index.js";
import "./step.js";

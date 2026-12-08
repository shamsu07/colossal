// A counter that asks the outside world how much to add: the Go twin of agents/counter.
//
// When an event arrives, the agent reads `count` from its state (0 if unset) and asks for an
// amount. When the result comes back, it writes `count + amount` and finishes. Between those two
// steps the count lives only in this instance's memory, so an evicted instance must be rebuilt by
// replay.
//
// Build it with: GOOS=wasip1 GOARCH=wasm go build -buildmode=c-shared -o counter.wasm
package main

import (
	"strconv"
	"unsafe"
)

// Copies the value of key into out and returns its length, or -1 if the key is unset.
//
//go:wasmimport rt kv_get
func kvGet(keyPtr unsafe.Pointer, keyLen uint32, outPtr unsafe.Pointer, outCap uint32) int32

// Stages a write of value to key; it is committed when the invocation finishes.
//
//go:wasmimport rt kv_put
func kvPut(keyPtr unsafe.Pointer, keyLen uint32, valuePtr unsafe.Pointer, valueLen uint32)

// Requests an external call; its result arrives as the next input.
//
//go:wasmimport rt call
func rtCall(requestPtr unsafe.Pointer, requestLen uint32)

// Input tags, the first byte of every input, and the statuses returned to the runtime.
const (
	event   = 0
	result  = 1
	waiting = 0
	done    = 1
)

var (
	input []byte
	// The count read when the invocation started, and whether it was read in this instance.
	count   uint64
	counted bool
)

// Returns a buffer of n bytes for the runtime to write the next input into.
//
//go:wasmexport agent_buffer
func agentBuffer(n uint32) unsafe.Pointer {
	input = make([]byte, n)
	return unsafe.Pointer(unsafe.SliceData(input))
}

// Handles the input in the buffer and reports whether the agent is waiting or done.
//
//go:wasmexport agent_step
func agentStep() int32 {
	switch input[0] {
	case event:
		count, counted = 0, true
		if value, ok := get("count"); ok {
			count = number(value)
		}
		request := []byte("amount")
		rtCall(unsafe.Pointer(unsafe.SliceData(request)), uint32(len(request)))
		return waiting
	case result:
		if !counted {
			panic("the count is in memory or was replayed")
		}
		put("count", strconv.FormatUint(count+number(input[1:]), 10))
		return done
	}
	panic("unknown input")
}

func number(text []byte) uint64 {
	n, err := strconv.ParseUint(string(text), 10, 64)
	if err != nil {
		panic(err)
	}
	return n
}

func get(key string) ([]byte, bool) {
	out := make([]byte, 256)
	n := kvGet(unsafe.Pointer(unsafe.StringData(key)), uint32(len(key)), unsafe.Pointer(&out[0]), uint32(len(out)))
	if n < 0 {
		return nil, false
	}
	return out[:n], true
}

func put(key, value string) {
	kvPut(unsafe.Pointer(unsafe.StringData(key)), uint32(len(key)), unsafe.Pointer(unsafe.StringData(value)), uint32(len(value)))
}

func main() {}

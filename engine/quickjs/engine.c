// The engine: QuickJS behind the few functions that the host calls. engine/README.md describes them.
//
// The adapter, written in JavaScript, does the rest. It finds what only the host can do in the global
// `host`, and puts its own function `host.step` there.

#include <stdlib.h>
#include <string.h>

#include "quickjs.h"

#define EXPORT(name) __attribute__((export_name(#name)))
#define IMPORT(name) __attribute__((import_module("rt"), import_name(#name)))

IMPORT(now) int64_t rt_now(void);
IMPORT(random) void rt_random(uint8_t *out, uint32_t len);
IMPORT(read) int32_t rt_read(const char *what, uint32_t len, char *out, uint32_t room);
IMPORT(log) void rt_log(const char *text, uint32_t len);
IMPORT(fail) _Noreturn void rt_fail(const char *reason, uint32_t len);

// Deep recursion has to end in a RangeError of JavaScript, at the same depth everywhere, long before
// wasmtime's own stack ends.
#define STACK_BYTES (256 * 1024)

static JSRuntime *runtime;
static JSContext *context;
static JSValue host;

static _Noreturn void fail(const char *reason) { rt_fail(reason, strlen(reason)); }

// Fails with the exception that JavaScript left.
static _Noreturn void fail_with_exception(void) {
    JSValue error = JS_GetException(context);
    const char *message = JS_ToCString(context, error);
    JSValue stack = JS_GetPropertyStr(context, error, "stack");
    const char *trace = JS_IsUndefined(stack) ? NULL : JS_ToCString(context, stack);
    char reason[4096];
    strlcpy(reason, message ? message : "an error without a message", sizeof reason);
    strlcat(reason, "\n", sizeof reason);
    strlcat(reason, trace ? trace : "", sizeof reason);
    fail(reason);
}

static JSValue check(JSValue value) {
    if (JS_IsException(value)) fail_with_exception();
    return value;
}

// QuickJS calls these where it would ask an operating system.
static int random_bytes(void *opaque, uint8_t *out, size_t len) {
    rt_random(out, len);
    return 0;
}

static int64_t clock_nanoseconds(void *opaque) { return rt_now() * 1000000; }

static int utc(void *opaque, int64_t time) { return 0; }

static JSValue host_random(JSContext *ctx, JSValueConst this, int argc, JSValueConst *argv) {
    size_t len;
    uint8_t *out = JS_GetUint8Array(ctx, &len, argv[0]);
    if (!out) return JS_EXCEPTION;
    rt_random(out, len);
    return JS_UNDEFINED;
}

// Returns the text that the host has for `what`, or undefined.
static JSValue host_read(JSContext *ctx, JSValueConst this, int argc, JSValueConst *argv) {
    size_t what_len;
    const char *what = JS_ToCStringLen(ctx, &what_len, argv[0]);
    if (!what) return JS_EXCEPTION;
    uint32_t room = 4096;
    for (;;) {
        char *out = js_malloc(ctx, room);
        if (!out) return JS_EXCEPTION;
        int32_t len = rt_read(what, what_len, out, room);
        if (len >= 0 && (uint32_t)len > room) {
            js_free(ctx, out);
            room = len;
            continue;
        }
        JSValue text = len < 0 ? JS_UNDEFINED : JS_NewStringLen(ctx, out, len);
        js_free(ctx, out);
        JS_FreeCString(ctx, what);
        return text;
    }
}

static JSValue host_log(JSContext *ctx, JSValueConst this, int argc, JSValueConst *argv) {
    size_t len;
    const char *text = JS_ToCStringLen(ctx, &len, argv[0]);
    if (!text) return JS_EXCEPTION;
    rt_log(text, len);
    JS_FreeCString(ctx, text);
    return JS_UNDEFINED;
}

// Text to UTF-8 and back, which would be slow in JavaScript.
static JSValue host_encode(JSContext *ctx, JSValueConst this, int argc, JSValueConst *argv) {
    size_t len;
    const char *text = JS_ToCStringLen(ctx, &len, argv[0]);
    if (!text) return JS_EXCEPTION;
    JSValue bytes = JS_NewUint8ArrayCopy(ctx, (const uint8_t *)text, len);
    JS_FreeCString(ctx, text);
    return bytes;
}

static JSValue host_decode(JSContext *ctx, JSValueConst this, int argc, JSValueConst *argv) {
    size_t len;
    const uint8_t *bytes = JS_GetUint8Array(ctx, &len, argv[0]);
    if (!bytes) return JS_EXCEPTION;
    return JS_NewStringLen(ctx, (const char *)bytes, len);
}

static JSValue host_async_context(JSContext *ctx, JSValueConst this, int argc, JSValueConst *argv) {
    return JS_GetAsyncContext(ctx);
}

static JSValue host_set_async_context(JSContext *ctx, JSValueConst this, int argc, JSValueConst *argv) {
    JS_SetAsyncContext(ctx, argv[0]);
    return JS_UNDEFINED;
}

static void on_rejection(JSContext *ctx, JSValueConst promise, JSValueConst reason, bool is_handled,
                         void *opaque) {
    JSValueConst arguments[] = {promise, reason, JS_NewBool(ctx, is_handled)};
    JSAtom name = JS_NewAtom(ctx, "onRejection");
    JS_FreeValue(ctx, check(JS_Invoke(ctx, host, name, 3, arguments)));
    JS_FreeAtom(ctx, name);
}

static const JSCFunctionListEntry host_functions[] = {
    JS_CFUNC_DEF("random", 1, host_random),
    JS_CFUNC_DEF("read", 1, host_read),
    JS_CFUNC_DEF("log", 1, host_log),
    JS_CFUNC_DEF("encode", 1, host_encode),
    JS_CFUNC_DEF("decode", 1, host_decode),
    JS_CFUNC_DEF("asyncContext", 0, host_async_context),
    JS_CFUNC_DEF("setAsyncContext", 1, host_set_async_context),
};

static void start(void) {
    JSRuntimeOptions options = {
        .version = JS_RUNTIME_OPTIONS_VERSION,
        .random_bytes = random_bytes,
        .realtime_clock = clock_nanoseconds,
        .monotonic_clock = clock_nanoseconds,
        .timezone_offset = utc,
    };
    runtime = JS_NewRuntime3(&options);
    context = runtime ? JS_NewContext(runtime) : NULL;
    if (!context) fail("no memory to start the engine");
    JS_SetMaxStackSize(runtime, STACK_BYTES);
    host = JS_NewObject(context);
    JS_SetPropertyFunctionList(context, host, host_functions,
                               sizeof host_functions / sizeof *host_functions);
    JSValue global = JS_GetGlobalObject(context);
    JS_SetPropertyStr(context, global, "host", JS_DupValue(context, host));
    JS_FreeValue(context, global);
    JS_SetHostPromiseRejectionTracker(runtime, on_rejection, NULL);
}

static void run_jobs(void) {
    JSContext *unused;
    int more;
    while ((more = JS_ExecutePendingJob(runtime, &unused)) > 0) {}
    if (more < 0) fail_with_exception();
}

EXPORT(alloc) void *alloc(uint32_t len) {
    void *room = malloc(len + 1);
    if (!room) fail("no memory for the input");
    return room;
}

EXPORT(load) void load(char *script, uint32_t len) {
    // The adapter comes first. Errors name the script, and an author wants to know their own.
    const char *name = runtime ? "agent.js" : "adapter.js";
    if (!runtime) start();
    JS_UpdateStackTop(runtime);
    script[len] = 0;
    JS_FreeValue(context, check(JS_Eval(context, script, len, name, JS_EVAL_TYPE_GLOBAL)));
    free(script);
    run_jobs();
    JS_RunGC(runtime);
}

// The text stays where it is until the next step.
static const char *result;

EXPORT(step) uint64_t step(char *event, uint32_t len) {
    JS_UpdateStackTop(runtime);
    if (result) JS_FreeCString(context, result);
    JSAtom name = JS_NewAtom(context, "step");
    JSValue argument = check(JS_NewStringLen(context, event, len));
    free(event);
    JSValue value = check(JS_Invoke(context, host, name, 1, &argument));
    JS_FreeValue(context, argument);
    // Without an argument, the adapter goes on with what became due, or says what the step came to.
    while (JS_IsUndefined(value)) {
        run_jobs();
        value = check(JS_Invoke(context, host, name, 0, NULL));
    }
    JS_FreeAtom(context, name);
    size_t size;
    result = JS_ToCStringLen(context, &size, value);
    JS_FreeValue(context, value);
    if (!result) fail_with_exception();
    return (uint64_t)(uintptr_t)result << 32 | size;
}

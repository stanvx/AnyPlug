/*
 * AnyPlug sharing engine for iOS: exports the state of game controllers as USB
 * gamepads to paired computers.
 *
 * Threads: every function may be called from any thread, also at the same time,
 * except anyplug_close, which must be the last call that uses the handle.
 * anyplug_set_state never waits for the network or another function and may be
 * called from an input callback. The others can take some milliseconds,
 * anyplug_stop and anyplug_close up to ten seconds; keep them off the main
 * thread.
 *
 * Memory: strings passed in are UTF-8, are copied, and may be freed after the
 * call. Strings returned, including errors, belong to the caller, who gives them
 * to anyplug_string_free. `error` may be NULL; it is only set on failure.
 */
#ifndef ANYPLUG_H
#define ANYPLUG_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#ifdef __clang__
#pragma clang assume_nonnull begin
#define ANYPLUG_NULLABLE _Nullable
#else
#define ANYPLUG_NULLABLE
#endif

typedef struct AnyPlug AnyPlug;

/* Controllers are numbered 0 to ANYPLUG_CONTROLLERS - 1. */
#define ANYPLUG_CONTROLLERS 4

enum {
    ANYPLUG_A = 1 << 0,
    ANYPLUG_B = 1 << 1,
    ANYPLUG_X = 1 << 2,
    ANYPLUG_Y = 1 << 3,
    ANYPLUG_LEFT_SHOULDER = 1 << 4,
    ANYPLUG_RIGHT_SHOULDER = 1 << 5,
    ANYPLUG_SELECT = 1 << 6,
    ANYPLUG_START = 1 << 7,
    ANYPLUG_HOME = 1 << 8,
    ANYPLUG_LEFT_STICK = 1 << 9,
    ANYPLUG_RIGHT_STICK = 1 << 10,
    ANYPLUG_UP = 1 << 11,
    ANYPLUG_DOWN = 1 << 12,
    ANYPLUG_LEFT = 1 << 13,
    ANYPLUG_RIGHT = 1 << 14,
};

/* Units of the GameController framework: sticks -1 to 1 with up and right
 * positive, triggers 0 to 1. Other values are limited to that. */
typedef struct AnyPlugState {
    uint16_t buttons;
    float left_x, left_y;
    float right_x, right_y;
    float left_trigger, right_trigger;
} AnyPlugState;

/* The status has changed while sharing is on. Called on a thread of the engine:
 * return soon, and call nothing of this library in it, but pass the news on to
 * another thread. Never called after anyplug_stop or anyplug_close returned. */
typedef void (*AnyPlugStatusChanged)(void *ANYPLUG_NULLABLE context);

/* `state_directory` is private to the app and keeps the keys; it is created if
 * it does not exist. `name` is shown on computers. NULL on failure. `context` is
 * only passed on, and must be valid until anyplug_close returns. */
AnyPlug *ANYPLUG_NULLABLE anyplug_open(const char *state_directory, const char *name,
                                       AnyPlugStatusChanged ANYPLUG_NULLABLE changed,
                                       void *ANYPLUG_NULLABLE context,
                                       char *ANYPLUG_NULLABLE *ANYPLUG_NULLABLE error);
void anyplug_close(AnyPlug *ANYPLUG_NULLABLE handle);

/* Listen for computers on `port`, 0 for any. Returns the port, or 0 on failure.
 * If it is already sharing, nothing changes. */
uint16_t anyplug_start(AnyPlug *handle, uint16_t port,
                       char *ANYPLUG_NULLABLE *ANYPLUG_NULLABLE error);
/* End all connections. Controllers and pairings are kept for the next start. */
void anyplug_stop(AnyPlug *handle);

/* Plug a controller in or pull it out, as computers see it. Pulling it out
 * releases all of its controls. */
void anyplug_set_connected(AnyPlug *handle, uint8_t controller, bool connected);
void anyplug_set_state(AnyPlug *handle, uint8_t controller, const AnyPlugState *state);

/* A new pairing code, such as "7K2M-Q9XD-4HVT", for one computer and `minutes`
 * (1 to 60). An earlier one stops working. NULL on failure. */
char *ANYPLUG_NULLABLE anyplug_open_pairing(AnyPlug *handle, uint32_t minutes,
                                            char *ANYPLUG_NULLABLE *ANYPLUG_NULLABLE error);
void anyplug_close_pairing(AnyPlug *handle);

/* Forget a computer and end its connections within about a second. */
bool anyplug_forget(AnyPlug *handle, const char *fingerprint,
                    char *ANYPLUG_NULLABLE *ANYPLUG_NULLABLE error);

/* JSON; NULL on failure:
 * {"sharing": true, "pairing": false,
 *  "computers": [{"name": "desk", "fingerprint": "0123456789abcdef"}],
 *  "controllers": [{"controller": 0, "fingerprint": "0123456789abcdef"}]}
 * `controllers` has those that are connected; the fingerprint is that of the
 * computer that uses it, or null. */
char *ANYPLUG_NULLABLE anyplug_status(AnyPlug *handle);

void anyplug_string_free(char *ANYPLUG_NULLABLE string);

#ifdef __clang__
#pragma clang assume_nonnull end
#endif
#undef ANYPLUG_NULLABLE

#ifdef __cplusplus
}
#endif
#endif

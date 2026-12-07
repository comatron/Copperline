# Vendored gilrs-core 0.6.8

Copied from crates.io (Apache-2.0 OR MIT, the gilrs developers), without the
examples and development dependencies. One change: `EVENT_THREAD_SLEEP_TIME`
in the two Windows back ends is 1 ms instead of 8 (WGI) and 10 (XInput), so a
button press waits at most a millisecond for the gamepad thread. Drop this
copy once upstream makes the interval configurable.

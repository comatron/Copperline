# Beam racing: design notes

Status: groundwork only; nothing is raced yet. This page records what the low-latency work has measured,
what a beam-racing mode would have to change, and why it is not a blind edit.

## Where the latency is now

With the frame lock engaged (`[display] frame_lock`), a frame is started so
that it reaches the display as late as possible. The log line
`frame lock: ... input to refresh N ms, work budget M ms` shows the result:
the input is sampled `N` ms before the refresh that shows the frame, and
`N = refresh period + hand-over slack (2.5 ms) + work budget`. On a 120 Hz
display with the measured budget that is about 24 ms; the same log line
now also splits the work into the part before the present call and the time
inside it (`average: X ms before the present call, Y ms in it`). If most of
the budget turns out to be time blocked inside the present call, the budget
can shrink without any new technique, and that is the first thing to read
from the next log.

## What beam racing would add

Today the whole frame must be finished before its refresh starts. Racing the
beam emulates and paints the frame in strips just ahead of the display's
scan-out, so the input is sampled roughly one strip before the first row is
shown instead of one whole budget before it. The expected gain is the budget
minus one strip, about 8 to 12 ms here.

The pieces that exist:

- `RenderInput::from_bus_strip` snapshots beam lines `first..=last` of the
  frame in progress (compiled for tests only so far), and the unit test
  `strips_painted_behind_the_beam_match_the_finished_frame` proves strips
  painted behind the beam equal the finished frame pixel for pixel.
- A strip costs 0.1 to 1.2 ms to render.
- `Emulator::debug_run_to_beam` stops the machine at a beam position.

The pieces that do not exist, and why each is the hard part:

1. **Stepping in strips.** `step_frame` runs a CPU-budget quantum through the
   real-pacing, run-ahead, rewind and statistics machinery. A strip-wise path
   has to keep all of that consistent, so it needs its own entry point that
   stops at a beam line without involving the debugger's stop state.
2. **Presenting inside a refresh.** A vsync-locked swapchain shows a finished
   image once per refresh. Racing needs the display to take strips as the
   scan passes them, which means presenting with tearing allowed
   (`PresentMode::Immediate`, flip model with tearing, ideally fullscreen) at
   the strip boundaries. Each present must find only rows the scan has not
   reached yet changed, so the scan position has to be estimated from the
   display clock (`frame_lock::clock`) and a safety margin of one strip kept.
3. **Cadence.** At 120 Hz each emulated frame is shown for two refreshes. Only
   the first scan can be raced; the second shows the finished frame.
4. **Texture upload.** `Scaler::upload_picture` uploads the whole picture;
   racing wants a row range.
5. **A fallback.** A strip that is late must not tear the picture; the mode
   has to fall back to the whole-frame path for that frame and count it.

## What exists now

- `Emulator::step_frame_to_line(line)` steps a frame-aligned machine until
  the beam reaches `line` of the frame in progress (or the frame ends) and
  reports whether it ended. Pacing and frame statistics are touched only when
  the frame ends. The test `a_frame_stepped_in_strips_ends_like_a_whole_frame`
  requires the same state blob, frame count and time as `step_frame`.
- `COPPERLINE_BEAM_RACE_PROBE=1` (diagnostic, frame lock engaged, no run-ahead,
  no debugger stepping) emulates each frame in eight strips and logs next to
  the frame lock line: `beam race probe: ... emulation would have to start N ms
  before the scan on average, M ms at worst (whole frames now: K ms)`. It
  assumes 0.6 ms per strip to paint and upload and a 1.5 ms margin, and places
  the strips on a roughly estimated first picture line. Presentation is
  unchanged, so it costs nothing visible. It answers whether a raced frame
  could start earlier than the whole-frame path does.

## Order of work

1. Read the split in the frame lock log; shrink the budget if present-call
   blocking dominates (no new technique, no tearing risk).
2. Un-gate `from_bus_strip`, add the strip-stepping entry point, and prove in
   a test that a frame stepped in strips ends in the same machine state as a
   whole frame (including audio and the frame counters).
3. Add partial texture upload and a dry-run that paints strips behind the beam
   and logs, per second, how many were ready before the scan reached them,
   without changing what is presented.
4. Only then present strips with tearing allowed, behind a default-off switch.

Steps 2 and 3 can be checked headlessly; step 4 needs a display and a log
from the real machine.


## Groundwork for the CRT-shader and bezel path

- `vendor/pixels`: `Pixels::upload_rows_next(first, last)` makes the next
  render upload only those texture rows instead of the whole buffer (the
  request is consumed by that render).
- `present.rs`: `copy_present_frame_rows`, `copy_tv_aperture_to_window_rows`
  and `copy_window_present_frame_rows` compose a row range of the presented
  texture; `window_dst_rows_for_source` maps presentation rows to the
  texture rows they land on. The unit test
  `row_range_composes_add_up_to_the_whole_frame_copy` checks that banded
  composing equals the whole-frame copy for plain, TV-aperture and
  tube-glass modes.

Nothing uses these yet; the strip engine, the redraw path that presents a
partial picture, and the controller are still to be written.

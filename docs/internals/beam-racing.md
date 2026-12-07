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


## Racing on the shader and bezel path (experimental)

`[display] beam_race` (default true) turns it on; `COPPERLINE_BEAM_RACE=1` forces it on and `COPPERLINE_BEAM_RACE_OFF=1` forces it off. With the frame lock
engaged, a frame is emulated in `COPPERLINE_BEAM_STRIPS` strips (default 4,
2 to 16). For each strip, `src/video/window/beam_race.rs`:

1. steps the machine to the strip's last line (`step_frame_to_line`);
2. renders the strip's lines (`RenderInput::from_bus_strip`) into a field
   that keeps the previous frame's rows below the beam;
3. runs that field through the finished frame's own placement
   (`post_process_rendered_field`, then the direct line doubling), finds the
   presentation rows that changed against what the texture shows;
4. composes only those rows (`copy_window_present_frame_rows`) and uploads
   only those texture rows (`Pixels::upload_rows_next`);
5. waits until the scan reaches the strip, then presents through the
   ordinary scaler, CRT and bezel passes using the setup captured from the
   last ordinary redraw (`Template`), with the surface in `Immediate` mode.

The finished frame is rendered and presented the ordinary way afterwards and
compared with what the strips showed (`compared with the finished frame` in
the log). The frame lock's lead for such frames is the controller's `lead`
(starts at 4.5 ms, shrinks while strips are ready in good time, grows the
moment one is late) instead of a whole frame.

Raced only: standard 15 kHz scan, not interlaced, 1x canvas, overscan `tv`,
no phosphor, no tint, no overlay/panel/OSD/recording, main-thread present
path (no present or render worker), shader and/or bezel pass active, no
run-ahead/warp/debugger. Otherwise the ordinary path runs and the log says
why ("standing by, ...").

Tuning: `COPPERLINE_BEAM_MARGIN_US` (default 1500) is how long before the
scan a strip is presented, `COPPERLINE_BEAM_OFFSET_US` moves the assumed scan
timing (positive = later) if the tear lines sit visibly off.

Known gaps: the scan time of a row is estimated (4 % blanking share, picture
span from the bezel opening); interlaced and programmable scans, the plain
(no shader, no bezel) path and the worker paths are not raced; a frame whose
picture setup changes mid-frame skips the strips that no longer match.

## Last strip and catch-up

The frame ends at the line after the last picture line, so the last strip cannot be
rendered mid-frame. After the frame has finished, the exact picture is rendered
at once and compared with what the strips showed. Rows that still differ
(normally the last strip) are composed and presented once, timed to the scan
position of the first differing row. The log counts "equal" and "different"
frames. The lead controller now runs after every raced frame.

## Strip cost and the default of two strips

A strip costs its share of the emulation (about 1.25 ms at four strips), the render of its
lines (0.5 to 0.8 ms) and the present call (about 0.5 ms). At 120 Hz and four strips the
scan allows only 2.08 ms per strip, so each strip ran about 0.4 ms later than the one
before and no lead could absorb it (the next strip starts only after the previous one was
presented at its scan time). Two strips leave 4.15 ms against roughly 3.7 ms of work and
are the default. The "equal" count now includes frames where only the last strip differs,
which is expected.

## Strip layout: three quarters raced, last quarter from the finished frame

The last part of the picture can only be shown once the frame has finished: the rest of
the emulation, the exact render, the compose and the present take about 4 ms. That work
starts when the previous strip is presented, so the last strip must begin at least that
much later in the scan, which for a 120 Hz display means three quarters down. The strips
therefore share the top 75 % of the picture (default two strips, so one strip of 75 %) and
the last 25 % is caught up from the finished frame. Even strips of half the picture left only
about 4 ms for that work and the bottom third arrived late, showing the previous frame.

## Planning a raced frame

`FrameScheduler::plan` used to ask for the whole lead (up to 14 ms) from the moment the
previous frame finished. A raced frame finishes well into its refresh pair (the last
quarter is caught up at 75 % of the scan), so `now + lead` fell past the next pair and
every frame was aimed one pair later: 40 fps, speed 0.67, and the picture lagged. A raced
plan now asks for at most 7 ms (the first strip's emulation and render) from `now`; the
frame starts as early as it can and the lead only moves its nominal start.

## Plain scaler pass

The raced present repeats the last ordinary one, so it works for the plain scaler pass
(no shader, no bezel) as well as the CRT/bezel pass. For the plain pass the picture's span
on the surface comes from the extent of its draw rects. Overscan still has to be `tv`.

## Picture uploaded separately

Without shader or bezel the ordinary present samples the picture from its own upload (a
`PictureFrame` and a picture map on the display draw) and the window texture holds no
picture. Raced presents do the same: the template keeps the draws with their maps and each
present uploads the whole presentation buffer as it stands (strips composed so far, older
rows below), so the plain path looks exactly like the ordinary one, including the rows the
aperture crop leaves black in the window texture. Racing stands down if the picture is a
native glass rather than the presentation buffer.

## Rows below the last strip

The strips cover the top three quarters of the picture. In every strip
present the rows below them are not rendered yet in that frame, and the
raw field holds nothing current there. They are taken from the previous
exact frame (what the picture shows at that moment) instead, so the bottom
strip no longer shows stale or black rows before the catch-up replaces it.

## Lead controller tuning

A late strip raises the lead by half its lateness plus 0.1 ms, and a frame
whose strips all had slack lowers it by 0.1 ms (before: the full lateness
plus 0.3 ms up, 0.04 ms down). With the shader and bezel, a strip is late
by 1 to 2 ms every few dozen frames; the old steps kept the lead near the
14 ms ceiling, the new ones let it settle lower at the price of more
occasionally late strips (a displaced seam, not a wrong picture). The two
constants `LEAD_LATE_EXTRA_US` and `LEAD_STEP_DOWN_US` hold the values.

## 60 Hz displays

The frame lock accepts refresh periods up to 17 ms, so a 60 Hz display runs
NTSC at one refresh per frame (about 0.3 % fast). Racing needs nothing else:
the strips are timed against `period`, and a frame's scan is one refresh.
Without racing the plain lock's deadline (hand-over about one period plus
2.5 ms before the refresh) was only measured at 120 Hz, so at 60 Hz switch
Frame Lock off if frames stutter while racing stands by. PAL needs a 100 Hz
display (one refresh per frame at 50 Hz is not allowed, 50 Hz > 17 ms).

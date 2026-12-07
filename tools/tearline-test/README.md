# Tearing test (macOS)

A small standalone Metal program, not part of the emulator, that answers
whether beam racing is possible on a given Mac and display: can a new
picture appear in the middle of a refresh, and at a chosen moment?

```sh
xcrun swiftc -swift-version 5 -O -o risstest main.swift
MTL_HUD_ENABLED=1 ./risstest
```

It opens fullscreen with display sync off and first measures for about
35 seconds: two pictures per refresh with three and two drawables at three
moments, reporting how long a drawable took, how late the picture was
handed over and when macOS says it reached the screen. The Metal HUD shows whether the
layer goes to the display directly or is composited.

- Test 1 (one yellow mark): a bar sweeps across. Broken, offset pieces mean
  tearing happens.
- Test 2 (two yellow marks): two pictures per refresh, the bar left at the
  refresh and right part of a refresh later. A bar on the left above and on
  the right below, with a calm boundary that the arrow keys move, means the
  moment can be chosen well enough for beam racing. A single bar means the
  display only ever takes one picture per refresh.

Space switches tests, V toggles display sync (green square: off, red: on),
Esc quits.

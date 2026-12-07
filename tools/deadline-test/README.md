# Presentation deadline test (macOS)

A small standalone Metal program, not part of the emulator, that answers how
long before a refresh a picture must be handed over, with display sync on, to
appear in that refresh. A frame loop that computes each emulated frame as late
as possible needs this number.

```sh
xcrun swiftc -swift-version 5 -O -o fristtest main.swift
./fristtest
```

It opens fullscreen, hands over one picture per NTSC frame (every refresh at
60 Hz, every second one at 120 Hz) at leads from 12 ms down to 1 ms, with
three and two drawables, and reports for each how far from the aimed-at
refresh macOS says the picture reached the screen. It runs for a little over a
minute without input and quits by itself. Esc quits early.

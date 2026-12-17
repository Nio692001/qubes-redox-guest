# qubes-audio (Xen/Qubes, this fork)

qubes-audio: sound from a Redox qube, played by dom0 (or the audio qube), as a Linux
qube's PulseAudio module module-vchan-sink does.

Redox side: this is the `audiohw` driver that Redox's mixer, audiod, writes to: chunks
of 512 stereo frames, signed 16-bit little-endian at 44.1 kHz, and a blocking write paces
the mixer. Qubes side: dom0's pacat-simple-vchan (started for every qube whose audiovm is
dom0) connects as the vchan client to two ports the qube offers: 4713 carries the sound
to dom0, in exactly that format; 4714 carries recorded sound back and, from the qube,
4-byte commands (sink cork/uncork, source start/stop).

While dom0 isn't connected, chunks are dropped at real-time pace, so programs that play
sound don't stall. After about a second of silence the stream is corked (dom0 stops
playing silence) and uncorked at the next sound, as module-vchan-sink does when
PulseAudio suspends the sink. Recording isn't offered: Redox has no sound input.

## Files

- `19_qubes-audio.service`
- source: `src/` (1 files)

## Logs

Daemons here log to `/scheme/logging/xen/<daemon>/<daemon>.log` (and `.ansi.log`), like other Redox drivers.

Generated 2026-11-26 from the module comment in `main.rs`; edit that comment, not only this file.

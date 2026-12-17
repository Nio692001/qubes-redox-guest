# qubes-audio(8)

## NAME
qubes-audio - sound from a Redox qube, played by dom0

## SYNOPSIS
Started at boot by `19_qubes-audio.service`.

## DESCRIPTION
The `audiohw` driver Redox's mixer, audiod, writes to: chunks of 512 stereo frames, signed
16-bit little-endian at 44.1 kHz, with a blocking write pacing the mixer. On the Qubes side
dom0's pacat-simple-vchan (started for every qube whose audiovm is dom0) connects as the
vchan client to two ports the qube offers: 4713 carries the sound to dom0 in that format;
4714 carries recorded sound back and, from the qube, 4-byte commands (sink cork/uncork,
source start/stop), as a Linux qube's module-vchan-sink.

While dom0 isn't connected, chunks are dropped at real-time pace, so programs that play sound
don't stall. After about a second of silence the stream is corked and it is uncorked at the
next sound.

## LIMITS
No recording: Redox has no sound input. The vchans are offered to dom0 only, so a sys-audio
can't be the audio domain yet.

## SEE ALSO
qubes-gui(8)

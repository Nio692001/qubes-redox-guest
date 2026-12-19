# Example 2: the GUI agent and signals (qubes-gui, then orbterm)

**What it is.** On Redox, a signal sent to a program waiting for events makes the wait return the error `EINTR` ("interrupted system call"). That is not a real error: the program should just wait again. The Redox Qubes GUI agent treated it as fatal, so any signal crashed it and took the whole display down. Later, the same class of bug was found and fixed in the terminal, `orbterm-qubes`.

**Who did what.**
1. The GUI agent fix: Claude Opus 5.5 in a Claude Code session (Claude desktop app), 12 December.
2. The orbterm fix: made on 17 December in the multi-agent workspace, attributed in our notes to Google Antigravity (no session log kept) and reviewed by OpenAI Codex.
3. The owner set the order of work and approved each image before it went to the test machines.

## 1. The task (12 December, 21:58 UTC)

An AI security review had listed findings that had never been tried on Redox. One (labelled L8) suspected that Orbital's GUI stream "may lose framing after a stall". The coordinating session asked for it to be tested:

> 2. Test the review fixes that were never run on Redox. On [the app qube] (it has a GUI): the L8 GUI path, with an Orbital window under a forced send stall. [...]

## 2. The test that found the crash

To force a stall, the session wrote a script that opened a terminal window flooding output, then froze the GUI agent for 20 seconds with `kill -STOP` and resumed it with `kill -CONT`:

```sh
kill -STOP $G; echo "qubes-gui stopped at $(date +%T)"; sleep 20; kill -CONT $G; echo "qubes-gui continued at $(date +%T)"; sleep 8
```

The GUI agent did not survive. A control run without the flooding window, on a freshly restarted qube, gave the same result: `after: 0 qubes-gui threads`. The system log showed why:

```
thread 'main' (1) panicked at drivers/xen/qubes-gui/src/main.rs:855:38:
qubes-gui: event: Error `Interrupted system call` 4
```

The suspected framing problem never happened. The real finding was that a 2-second stop was enough to crash the GUI. The session reproduced it on a second test qube before changing anything: "Reproduced on [the second test qube] too."

## 3. The fix

```diff
-        .chain(event_queue.map(|e| e.expect("qubes-gui: event").user_data))
+        // A signal (a stop and continue, a child exiting) interrupts the wait with EINTR;
+        // that is not an error, so wait again instead of taking the display down.
+        .chain(event_queue.filter_map(|e| match e {
+            Ok(e) => Some(e.user_data),
+            Err(err) if err.errno() == syscall::EINTR => None,
+            Err(err) => panic!("qubes-gui: event: {err}"),
+        }))
```

The commit message: "qubes-gui: wait again on EINTR instead of panicking (a stop/continue or any signal took the GUI agent and the display down [...])".

## 4. Test after the fix

The new image was put through the standard checks, then the same signal test, harder: five 4-second stops and one 20-second stop in a row.

```
calls25 ok=25
prod-2loop in_ok=60 out: ok=300 bad=0 end=1 ok=300 bad=0 end=1 62s
after 5x4s + 1x20s stops: 3 threads, pid 42
```

The GUI agent is still running, with the same process ID. The session's summary to the owner was plain about what the test did and didn't show:

> **L8 (GUI):** stopping the GUI agent for even 2 s made it crash and take the display down with it. I fixed that and it now survives stops of up to 60 s. The L8 code paths themselves never ran, because Orbital's writes never blocked, even over a 60 s stall.

## 5. The same bug class, later, in orbterm (17 December)

The Qubes terminal, `orbterm-qubes`, had the same weakness in more places: its event queue, terminal (PTY) setup and I/O, and the waits for its child process. The Drop 2 fix (`e31ecbc4`) adds one module that treats `EINTR` as "try again" throughout, plus 10 unit tests for it. Those tests are in the released `redox/orbterm/redox-orbterm-qubes.patch`. The Drop 2 checks on real hardware record this orbterm build (`e31ecbc4`) in the image they tested.

The record for this step is thinner than for the GUI fix. Our notes from the time say Antigravity wrote it and Codex reviewed and approved it. No Antigravity session log was kept, so the steps that led to it can't be shown in the same detail.

## 6. What this example shows

1. A test written to check one suspected problem found a different, real one, and the report said so instead of declaring the original suspicion confirmed.
2. The fix was small and specific: only `EINTR` is retried, and every other error still stops the program.
3. The lesson carried over to a second program, but the record of that second step is weaker, and this example says so.

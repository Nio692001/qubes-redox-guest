# Redox OS `orbterm` Qubes patch (Drop 2)

This directory contains the unified `orbterm` Qubes integration and reliability
patch (`redox-orbterm-qubes.patch`) built into `orbterm-qubes`.

1. **Upstream `orbterm` base commit:** `5cc7a2d8a50c3aeae4196a7b5661b5e36a23b0bb`
2. **Drop 2 target commit:** `e31ecbc4cdf8e69aced3044b7ba295776da7bd9f`

Summary of included changes (`src/*.rs` only):

1. Qubes clipboard key bindings (`Ctrl+C`, `Ctrl+Shift+C`, `Ctrl+V`) and foreground process-group job control (`before_exec.rs`, `console.rs`).
2. `EINTR` (Interrupted system call) retries across Redox `EventQueue`, pseudo-terminal (`PTY`) open/`grantpt`/`unlockpt`/`TIOCSWINSZ` setup and resize, `poll_child_exited`, and PTY read/write (`eintr.rs`, `getpty.rs`, `handle.rs`, `main.rs`).
3. Monotonic timer polling (`/scheme/time/4`, `200 ms` idle child poll and `10 ms` write retry) so silent shell exit is detected without subsequent window or terminal activity.
4. Non-blocking PTY write draining (`drain_input_nonblocking`) preserving unwritten suffix bytes across short writes and `WouldBlock` backpressure instead of dropping input or terminating the shell.

Apply against the base commit:

    git apply redox-orbterm-qubes.patch

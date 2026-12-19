# Example 1: the fork-time lock deadlock (relibc, then a fork server)

**What it is.** On the test laptop, the Qubes call agent (`qrexec-agent`) sometimes stopped answering under load. The cause turned out to be a Redox-specific problem: `fork()` in a multi-threaded program copies locks that other threads hold at that moment, and Redox's runtime locks are spin locks. A copy that inherits a held lock spins at full CPU forever, before it can start the service it was forked for.

**Who did what.** Claude Opus 5.5, in a Claude Code session in the Claude desktop app, did the diagnosis, both fixes and the tests (12-13 December). The tasks came from the coordinating Claude session. The owner set the rules for the test machines and carried the test image to the test laptop by hand (one approved copy step each time).

## 1. The task (12 December, 07:58 UTC)

After a night of automated tests showed stalls, the coordinating session asked:

> 1. Diagnose the 12 approws FAILs and 5 callout stalls. Is it a guest bug, a harness or timing issue, or something the [earlier] fixes already cover? [...]
> 2. If it's a guest bug: write the fix, build it, test it on the [workstation test qube] [...]. If it's a harness bug: fix the job and give the new job hash.
> Report the cause and the recommendation in plain words.

The stall never appeared on the faster workstation (40 clean rounds), so the session first tried to provoke it there by adding random 0-5 ms delays in the communication paths. That build stayed clean too (10 of 10 rounds). A diagnostic build with a watchdog was then run on the test laptop overnight.

## 2. The diagnosis (12 December, 09:26 UTC)

From the session's report to the coordinator:

> In every stall, a forked child of qrexec-agent spins at 100% CPU in user space and never reaches exec: [...]
>
> READING: a spin lock that another agent thread held at the moment of fork. The child inherits the lock in its held state, and nobody in the child can release it. relibc's allocator is fork-protected (pthread_atfork in allocator/sys.rs), so the suspects are relibc's or redox-rt's other spin locks that the child takes before exec [...]
>
> CANDIDATE FIXES:
> 1. A fork server in the agent, as Linux's qrexec has. A helper process forked at agent start, before any thread exists, does every fork+exec, so a child can never inherit a held lock. This is the structural fix [...]

## 3. First fix: clear the inherited locks (relibc)

The session chose the smaller fix first. In the child right after `fork()`, where only one thread exists, it releases the locks it knew of:

```diff
+    /// [...]: in a fork child only the forking thread exists, so a lock word left LOCKED by
+    /// another parent thread at fork time can never be released; clear it there.
+    pub unsafe fn force_unlock(&self) {
+        self.lockword.store(Self::UNLOCKED, Ordering::Release);
+    }
```

```diff
         let r = redox_rt::proc::fork_impl(&redox_rt::proc::ForkArgs::Managed);
+        if matches!(r, Ok(0)) {
+            unsafe { path::fork_child_reset_cwd_lock() };
+        }
```

It reported a result it couldn't explain, and kept the image off the test laptop until it was clearer:

> The fix image has hit a problem on the [workstation]: the first two-loop round [...] stalled. It looks different from the [test-laptop] stalls. The qube was nearly idle (about 3% CPU), not spinning [...]
>
> That is the first stall the [workstation] has ever shown, and it came on the first round with my fix. So the fix may have caused it rather than the [workstation] finally reproducing the [test-laptop] stall. [...] The fix image stays off the [test laptop] until this is clear.

After 13 of 14 clean rounds it handed the image on, stating the caveat: "I can't explain that one stall [...] one stall isn't enough to blame the fix."

## 4. The first fix was not enough (12 December, 22:27 UTC)

The next night on the test laptop showed the same stall, less often. The automated check had also misreported it:

> The two [second-night] fails are real Redox stalls, not harness noise. [...] a forked qrexec-agent child [...] runs at 100% CPU [...] for over 3 minutes. [...]
> What it means: [...] that fix covered some of the locks but not all. Some other lock, or a spin loop, is still taken after fork. It's a guest bug [...]
> Why it said "fail": the harness only looked for stalls during the incoming loop. A stall that starts after the incoming loop ends was scored as a fail.

The session fixed the test script as well, so this shape is now counted as a stall.

## 5. Second fix: the fork server

The session then built the structural fix it had named first. The released source (`redox/drivers/xen/qrexec-agent/src/forksrv.rs`) explains it:

```rust
//! Fork server: every service the agent runs is forked by a helper process that the
//! agent forks first thing in main(), before any thread exists.
//!
//! Why: on Redox, fork() in a multi-threaded process copies the memory of locks other threads
//! hold at that moment (redox-rt's locks are spin locks). The child then spins on such a lock
//! for good, before it reaches exec: fork-during-thread stalls. The relibc fix (8600b30a)
//! clears the locks it knows of in the child; the bench still showed a pre-exec child at
//! 100 % CPU (observed 2026-12-12). The helper has one thread and never makes one, so
//! nothing it forks can inherit a held lock, whatever lock it is.
```

Tests on the workstation before it went to the test laptop: 25 of 25 single calls, 600 calls in two-loop rounds with no failures at 1 and 2 virtual CPUs, 10 of 10 fresh boots without a stall, and a Linux test of the helper (9 cases, 0 failures).

## 6. Result (13 December, 05:57 UTC)

> The first fork-server [test-laptop] run [...] was clean on every check, and the watchdog shows no stalled child. [...]
> - **Two-loop rounds:** 6 of 6 [...] and 6 of 6 [...]. Every round had 60 of 60 calls in and 300 of 300 out on each of two loops, with no failed read-backs and no stalls. [...]
> - For contrast, the same scan of yesterday afternoon's [second-night] run shows a child at 4 minutes of CPU across 24 running samples. That's the stall the fork server removes.

The run was then repeated back to back through the night, with every run clean.

## 7. What this example shows

1. The AI tracked down a timing bug that only appeared on slower hardware. To do it, it added its own instrumentation rather than guessing.
2. It said openly when a result didn't fit, and held back an image it wasn't sure of.
3. Its first fix was incomplete. The next test showed that, and the AI moved to the structural fix it had named at the start.
4. **Gap:** the release images also carry the relibc lock fix, but that relibc change is not yet published as a patch. It is listed for the next drop.

# AI errors

An append-only list of mistakes made by AI agents in this project. Nothing is removed or softened
once listed. If an entry turns out to be wrong, a correction is added below it.

Each entry gives: date, model, what was wrong, how it was caught, the effect and the fix. Entries
before 18 December 2026 come from the worked examples and checks described in
[PROVENANCE-REDOX.md](../PROVENANCE-REDOX.md); the model is named only where the records name it.

## Before 18 December 2026

### 12 December: the first fix for the fork-time lock deadlock was incomplete (relibc)

1. **Model:** Claude Opus 5.5 (Claude Code in the Claude desktop app).
2. **What was wrong:** after `fork()` in a multi-threaded program, a child could inherit a held
   spin lock and spin forever. The first fix released the locks the session knew of, but not all.
   The automated night check also scored the remaining stall as a plain failure, because it only
   looked for stalls during the first test loop.
3. **How it was caught:** the next night on the test laptop showed the same stall, less often.
4. **Fix:** a fork server (13 December), and the check now counts that shape as a stall.

### Before 12 December: the GUI agent crashed on any signal

1. **Model:** the original code's model is not pinned down in the example. Almost all of this
   fork's code was written by Claude (see PROVENANCE-REDOX.md, section 2).
2. **What was wrong:** the Qubes GUI agent treated `EINTR` (an interrupted wait) as fatal, so any
   signal crashed it and took the whole display down.
3. **How it was caught:** a stress test by Claude Opus 5.5 on 12 December that paused and resumed
   the agent while a terminal flooded output.
4. **Fix:** 12 December. The same class of bug was later found and fixed in `orbterm-qubes`
   (`e31ecbc4`, 17 December). Our notes attribute that fix to Google Antigravity, but no
   Antigravity session log was kept.

### 16 December: Codex named as a code author

1. **Model:** not established. The Drop 1 provenance document, the README and the Drop 1 forum
   post were written by AI agents in the multi-agent workspace.
2. **What was wrong:** they said OpenAI Codex wrote some of the fork's code. The surviving Codex
   records show reviews only, and no changes to Redox source.
3. **How it was caught:** the provenance review of 18 December, against the session records.
4. **Fix:** the corrected PROVENANCE-REDOX.md and a follow-up forum reply. The README and the
   Drop 1 forum post still need the same correction.

### 17 December: errors in the Drop 2 from-source guide (open)

1. **Model:** not established (multi-agent workspace).
2. **What was wrong:** the guide gives a 39-character orbterm hash, which is mistyped. It checks
   out a Redox base commit that exists only in the private fork, and it gives no way to get the
   patched relibc the images use. Some source comments still carry internal tracker labels.
3. **How it was caught:** the provenance review of 18 December.
4. **Fix:** planned for the next drop. Not fixed yet.

### 17 December: USB test count not confirmed (open)

1. **Model:** not established.
2. **What may be wrong:** the documents say 277 USB, xHCI and USB-IP tests. A static count of
   `#[test]` in the released source gives 263. The difference may be tests declared another way,
   so this is not yet confirmed as an error.
3. **Fix:** to be checked before the next drop.

## From 18 December 2026

New entries are added as they are found. Each names the model from the commit's `AI-Model`
trailer or the session record, and links the session record in [sessions/](sessions/).

### 24–25 December: Drop 3 (rx-61) mistakes, all Claude Opus 5.5 (Claude Code, T3 Code)

The session records are listed in the Drop 3 provenance record. The cross-provider reviewers were
Codex gpt-6.3-astra, Claude Opus 5.5 and Gemini Neon.

1. **The first PVH tick fix was not robust.**
   1a. A single failed clock read brought the stall back. Descheduling could skew the measured
       rate. HVM could tick from two timers. A count of 0, or a count far off, could be armed.
   1b. Caught by: four cross-provider review rounds and three-provider fuzzing.
   1c. Fixed in kernel `b39dc16da`, `26e51aa66`, `8c4b8b2c4`, `4714aef83` and `a35fd5dde`.
2. **Code comments said Xen's local APIC timer counts at 1 GHz.**
   2a. Caught by: the bench measured 100 MHz.
   2b. Fixed in `03612f734`.
3. **Two bench checks gave false passes or could not pass.**
   3a. One bench check used `grep -E`, which Redox's `grep` lacks.
   3b. One updater check matched the updater's own "skipped" line as a pass.
   3c. Caught by: reading the full output.
   3d. Fixed in the test jobs.
4. **The updater hand-off assumed the agent path `.../vmupdate/agent/entrypoint.py`.**
   4a. The real path is `/run/qubes-update/agent/entrypoint.py`. The tests shared the wrong guess.
   4b. Caught by: a bench trace of the real updater.
   4c. Fixed in `10f63841f`.
5. **The first Rust tar unpacker could crash and over-write.**
   5a. It panicked on a short PAX record. Hard links could write without limit and could copy files
       from outside the archive.
   5b. Caught by: Claude and Gemini fuzzing. Each reproduced the panic.
   5c. Fixed in `364dd2d6c`.
6. **The update agent and the image checker had gaps.**
   6a. The update agent had a stale lockfile, ignored the protected list and accepted a malformed
       database or unsafe package names. Its log open could hang on a FIFO or follow a symlink.
   6b. The image checker passed a damaged partition table, and its GPT reader could crash on
       hostile fields.
   6c. Caught by: the reviews and fuzzing.
   6d. Fixed in base `344580675` through `c78c8da76` and tools `411d79eb5` and `2199a17eb`.
7. **The build scripts had faults.**
   7a. The RPM build unpacked the image without keeping it sparse.
   7b. Release checks in the assembly script did not stop the build.
   7c. One rebuild silently used the old kernel, because a staging request over the 16 KB limit
       did not run.
   7d. A `pkill` pattern matched its own command line.
   7e. A test count was reported as 21 when there were 18.
   7f. Caught by: the RPM script's own file-list check, Codex and Gemini reviews, a check of the
       image id, and a reviewer recount.
   7g. Fixed: the sparse unpack, separate checks, per-file staging with hash checks, anchored
       patterns, and the corrected count.
8. **The signing steps named the wrong signing qube.** (Claude Opus 5.5)
   8a. The copy blocks for the first signing round told the owner to pick a qube named "cvault";
       the signing qube is named "vault". Claude had carried the wrong name over from its own
       session summary without checking it.
   8b. Caught by: Claude, when the signed files arrived on the staging qube under
       `QubesIncoming/vault/`. No file went to the wrong qube; the owner picked the real qube.
   8c. Fixed: the second round's blocks name "vault", and the correction was stated in chat.
9. **The Drop 3 source tree would have undone a public docs commit.** (Claude Opus 5.5)
   9a. Claude built the Drop 3 public tree from Drop 2's tree and pinned Drop 2's `main` as the
       only accepted old state, without checking the public repository for later commits. A docs
       commit on 2026-12-18 (`d15219c`: the provenance record corrected, two worked examples added)
       would have been reverted.
   9b. Caught by: `publish.sh check` on the dev qube, which refused the unexpected `main` tree
       before anything was pushed.
   9c. Fixed: the docs commit's changes are in the Drop 3 tree; `publish.sh` accepts only `main`
       at `d15219c`; the offline rehearsal now starts from a bundle of the real public repository
       and checks that `main` still at Drop 2 is refused.
10. **A new session export overwrote the export a published record names.** (Claude Opus 5.5)
   10a. The Drop 3 session record (part 1) names its private export by sha256 `1604940d…` and
        says it is available on request. Exporting the same session again for part 2 replaced
        that file, because `provenance.py export` named files by date and session only. Claude
        ran the export without checking whether that name was already in use.
   10b. Caught by: Claude, right after the export, when listing the private store.
   10c. Not recoverable: the `1604940d…` file cannot be produced. The new export (`d3e7f945…`)
        contains the whole session, part 1 included.
   10d. Fixed: export now puts the hash in the file name and never replaces an existing file,
        with a test that failed before the fix. Part 1 carries a correction line that points to
        part 2.

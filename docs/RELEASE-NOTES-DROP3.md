# Release notes: Redox OS Drop 3 (`0.9.0-3`, tag `redox-drop3`)

**Drop 3 fixes the three problems a tester reported on Drop 2.** PVH qubes no longer stall at boot on CPUs without TSC-deadline. The Qubes updater now works on Redox templates. The root disk has about 4.8 GiB free instead of 296 MiB. Section 4 lists the tests and their limits.

## 1. Fixes in `0.9.0-3`

1. **PVH boot stalled until console keypresses** (most likely on AMD CPUs).
   1a. Cause: a PVH guest has no PIT and no HPET timer. The kernel's only tick was the local APIC TSC-deadline timer, and some CPUs don't have TSC-deadline. Without a tick, the kernel slept until some other interrupt arrived, and each keypress on the Xen console was such an interrupt.
   1b. Fix: under Xen, when TSC-deadline is missing, the kernel now runs the local APIC timer in periodic mode.
       1. It measures the timer's rate against Xen's clock and accepts the measurement only within 16 times of Xen's known rate. Otherwise it uses that known rate.
       2. Without a usable Xen clock, the tick also keeps kernel time.
       3. The old PIT interrupt is masked whenever the local APIC timer ticks.
2. **The Qubes updater started a Redox template and shut it down at once.** Three causes, each fixed:
   2a. `qubes.PostInstall` ran as the default user, so the template never got its Qubes features, `vmexec` included. It now runs as root, and a failing feature request is reported instead of being silent.
   2b. The updater unpacks its agent with `tar -xzf`, which Redox's `tar` can't do (no gzip, no hard links). Redox now does this one step itself, with strict limits: no paths outside the target directory, no symlinks or devices, at most 64 MiB written.
   2c. The updater's agent needs Python, which Redox doesn't have. Redox now answers that call with `qubes-update-agent`:
       1. It updates the packages you installed from a package repository.
       2. It never touches the image's own packages, such as the kernel, base, `orbital` and `orbterm`, which carry this fork's Qubes fixes. Those update only with a new template, through `qvm-template upgrade`.
3. **The root disk could not be grown.** The images now ship at 5 GiB (5120 MiB), the root size Qubes gives a template, with RedoxFS filling it.

## 2. Downloads

1. `qubes-template-redox-0.9.0-3.noarch.rpm`: the desktop template (`redox`), with Orbital.
2. `qubes-template-redox-minimal-0.9.0-3.noarch.rpm`: the minimal template (`redox-minimal`).
3. `qubes-kernel-redox-pvh-29bc072-1.noarch.rpm`: the optional dom0 PVH loader. It is unchanged from Drop 2. If you already installed it, keep it.
4. `redox-qubes-packages-0.9.0-3.tar.gz`: the manual overlay.
   4a. Its kernel and agents parts are new.
   4b. Its GUI, USB and PVH-loader parts are Drop 2's, byte for byte.
   4c. Every file in it is byte-identical to the Drop 3 desktop image.

## 3. Source revisions

| Component | Commit |
|---|---|
| Redox kernel (Xen HVM / PVH) | `9592d2fa4` |
| Base: Xen/Qubes agents, `qubes-vmexec`, `qubes-update-agent` | `c78c8da76` |
| Root-image tools | `bb903fdec` (code unchanged since `2199a17eb`) |
| `orbterm-qubes`, `qubes-gui`, USB stack (unchanged from Drop 2) | `e31ecbc4`, `f8ce40b5`, `4e6caaca` |
| PVH loader (unchanged from Drop 2) | `29bc072` |

| Image or file | Size (bytes) | SHA-256 |
|---|---|---|
| `redox-xen-rc3-prod-hvm.img` | `5368709120` | `60805e4df47d790512772de3676aae1cb47039e5bd8b6910117ddf922c38d9f7` |
| `redox-xen-rc3-minimal-hvm.img` | `5368709120` | `94e7311b10da184f01b5ba2da4f757406485d9baa64dc21145f07238b2ee7ca3` |
| `redox-qubes-packages-0.9.0-3.tar.gz` | `29058175` | `d27b30ee4fb01bd57d1a97f9b1215008661fea672c2e4bbe92ec75d0aeaaf596` |

| Release asset | Size (bytes) | SHA-256 of download | Signature |
|---|---|---|---|
| `qubes-template-redox-0.9.0-3.noarch.rpm` | `80221644` | `a24cfb1d994c91f184ce591e3499674646e7d3e66338333e618b56055098dde8` | RPM signature verified |
| `qubes-template-redox-minimal-0.9.0-3.noarch.rpm` | `69938126` | `dbbf84d9ba9cdde16e96fb94007ece5b79acc1526fd35b51a0ffa1de0bec13a2` | RPM signature verified |
| `qubes-kernel-redox-pvh-29bc072-1.noarch.rpm` (unchanged from Drop 2) | `87665` | `bef133cb3e59b11a2c467515ecdf10d7ebaa2d9c821dcc3bbc1b535ac464a2cb` | RPM signature verified |
| `redox-qubes-packages-0.9.0-3.tar.gz` | `29058175` | `d27b30ee4fb01bd57d1a97f9b1215008661fea672c2e4bbe92ec75d0aeaaf596` | `.asc` signature verified |

All three RPM signatures, the archive signature, both repository signatures (`repomd.xml.asc`, `SHA256SUMS.asc`) and all five `SHA256SUMS` entries were verified with the release key before publication.

## 4. Verification

| Check | Result | Details |
|---|---|---|
| PVH tick, Intel test machine (Xen 4.19) | **PASSED** | With TSC-deadline forced off in a test build, Drop 2's kernel stalled for 302 s, the tester's bug. Drop 3's kernel boots PVH in 8 s on the periodic tick. The unmodified kernel keeps TSC-deadline. |
| Full rehearsal on the final RPMs | **PASSED 7/7** | Desktop HVM at 1024 and 400 MiB, desktop PVH, minimal HVM and PVH. A plain install sets `vmexec`. The root is 5 GiB with 4,996,544 KiB free. The real `qubes-vm-update --force-update` reaches the agent, reports "nothing to update" (exit 0), writes the agent log and shuts the template down cleanly. |
| Unit tests | **PASSED** | Kernel calibration 13; `qubes-vmexec` 21; `qubes-update-agent` 10; service user 2; post-install scripts 5; image tools 38 cases on copies of the real image. |
| Independent review and fuzzing | **PASSED** | Codex, Claude and Gemini reviewed and re-checked every change. The final verdicts are in section 5. Fuzzing found a crash in the archive unpacker and a false pass in the image checker. Both are fixed, and the re-run fuzzing was clean, including 763,000 fuzzed archives. |

## 5. Limits

1. **The AMD case itself is untested.** The bench is Intel. The test forced TSC-deadline off to run the same code path. Please tell us your CPU model and whether PVH now boots without keypresses.
2. **Updating an installed app is untested,** because the bench has no internet. The "nothing to update" path is tested end to end. If you install an app with `qubes-pkg install` and then run the Qubes updater, please report the result.
3. **Templates installed from Drop 1 or Drop 2 very likely lack their Qubes features,** because of the cause behind fix 2a. This is inferred, not tested on an older install. Installing Drop 3 fixes it. After an in-place upgrade, run `qvm-run -u root --service <template> qubes.PostInstall` once in dom0.
4. **Final review verdicts.**
   4a. Kernel: Claude and Gemini approve. Codex asked for one more change, which is made; Codex has not re-checked it.
   4b. Agents: all three approve.
   4c. Image tools: Claude approves. Codex and Gemini approved with changes, which are made; they have not re-checked them.
5. **Codex declined to run hostile-input fuzzing.** Claude and Gemini ran it.
6. **Low-priority review items are left for a later drop.** The list is kept in the project notes.

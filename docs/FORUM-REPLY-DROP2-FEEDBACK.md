Thanks for the detailed testing. All three reports led to fixes, and they ship in Drop 3 (`0.9.0-3`).

**PVH hang:** found and fixed. Under PVH, Redox took its clock tick from a CPU timer feature (TSC-deadline) that some CPUs don't have, mostly AMD ones. Without it the kernel only woke up for other interrupts, and your keypresses were those interrupts. I reproduced the exact hang on my test machine by turning that feature off; Drop 3's kernel then boots PVH in about 8 seconds. Could you tell me your CPU model (`grep -m1 "model name" /proc/cpuinfo` in dom0) and whether Drop 3 boots PVH without keypresses for you? My test machine is Intel, so your result is the real test.

**Qubes updater:** fixed. It failed for three reasons:
1. The template never got its Qubes features at install time.
2. Redox's `tar` couldn't unpack the updater's agent.
3. The agent needs Python, which Redox doesn't have.

Drop 3 handles all three. On my test machine the real Qubes updater now runs against a Redox template, reports "nothing to update" and shuts it down cleanly.

It updates apps you installed from a package repository with `qubes-pkg install`. The system parts, and the fork's own `orbital` and `orbterm`, come with a new template through `qvm-template`. Updating an installed app through the updater is the one path I couldn't test offline, so a report from you would help.

**Storage:** the root disk now ships at 5 GiB with about 4.8 GiB free, instead of 509 MiB. Your home folder can grow too: in dom0 run `qvm-volume resize <qube>:private 10GiB` (or raise private storage in the qube's settings), then restart, and Redox grows `/home` at boot. Root changes in an AppVM are discarded at shutdown anyway, so apps belong in the template.

The release notes have the details and the test results.

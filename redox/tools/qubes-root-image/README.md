# qubes-root-image

Tools for the Redox Qubes template's root disk image (GPT: 1 BIOS boot, 2 EFI system,
3 RedoxFS "REDOX"). Run as root on the build machine, on a disposable copy of the image.
Needs sfdisk, losetup, python3 and the host redoxfs tools (redoxfs, redoxfs-resize).

1. `grow-root-image.sh IMG [MIB]`: grows the image to MIB (default 5120, the root size
   Qubes gives a template). It checks the layout first, moves the GPT backup header,
   extends partition 3 and grows RedoxFS offline. It refuses symlinks, a shrink, and any
   other layout.
2. `check-root-image.sh IMG [MIB]`: checks the size, the layout, both GPT headers and
   their entry arrays, that partition 3 reaches the end, and that RedoxFS fills it with
   the kernel present. Exit 0 only if every check ran and passed.
3. `layout.py` (reads `sfdisk --json` on stdin) and `gptcheck.py IMG`: the layout and
   GPT checks the two scripts use.
4. `test-image-tools.sh ORIG_IMG`: regression tests (38 cases) on copies of a real
   512 MiB image, including setup failures and a stuck filesystem process. Run it from
   an empty scratch directory.

Why: Drop 2 shipped a 509 MiB RedoxFS on a 5 GiB Qubes root volume, so testers could
not install apps in the template. Growing the filesystem automatically at boot
is a later, separate step.

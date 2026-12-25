# Redox OS kernel Xen patch (Drop 3)

This directory contains the unified Xen HVM and PVH kernel diff for Redox OS Drop 3 (`redox-xen-hvm.patch`).

1. **Upstream kernel base commit:** `73e92b4a7b6d19c68e97355e882ae66c0ca10e08`
2. **Drop 3 target commit:** `9592d2fa4`. Drop 1 and Drop 2 used `80e18e9f36bd3bb08a61f1e4e4f32e07c24dce68`.
3. **Included changes:**
   3a. Xen HVM hypercall detection, the PV console, XenStore and event channels, grant tables and unmap notifications, ballooning, poweroff and reboot hypercalls.
   3b. Futex, pipe, time and out-of-memory stability fixes, and the `/scheme/irq/bsp_apic_id` and IDT fixes.
   3c. New in Drop 3: under Xen without TSC-deadline (for example on AMD CPUs), a periodic local APIC tick. Its rate is measured against the Xen clock and bounded to 16 times Xen's nominal rate. It falls back to that rate without a usable clock. The legacy PIT interrupt is masked whenever the local APIC timer ticks.
4. **Comment text:** internal tracking references have been removed from code comments. The code itself is exactly the target commit's.

Apply against the clean upstream base commit:

    git apply redox-xen-hvm.patch

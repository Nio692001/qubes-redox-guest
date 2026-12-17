# Redox OS kernel Xen HVM patch (Drop 1)

This directory contains the unified Xen Hardware-assisted Virtual Machine (HVM)
kernel diff for Redox OS Drop 1 (`redox-xen-hvm.patch`).

1. **Upstream kernel base commit:** `73e92b4a7b6d19c68e97355e882ae66c0ca10e08`
2. **Drop 1 target commit:** `80e18e9f36bd3bb08a61f1e4e4f32e07c24dce68`
3. **Included changes:** Xen HVM hypercall detection, PV console, XenStore/event channels, grant tables and unmap notifications, ballooning, poweroff/reboot hypercalls, futex/pipe/time/OOM stability fixes, and `/scheme/irq/bsp_apic_id` / IDT fixes.

Apply against the clean upstream base commit:

    git apply redox-xen-hvm.patch

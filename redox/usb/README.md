# Redox OS USB / xHCI Group A patch (Drop 1)

This directory contains the Drop 1 USB host controller (`xhcid`), USB hub
(`usbhubd`), USB mass-storage (`usbscsid`), and USB HID (`usbhidd`) hardening
patch (`redox-usb-group-a.patch`). Note that the companion `qubes-usb` crate
updates are included directly under `../drivers/xen/qubes-usb/`.

1. **Redox base commit:** `8ad1aefd3fc88a2446793a449320a90c0ef9a70f`
2. **Drop 1 target commit:** `4e6caaca46e268cc4e8162e18dcbb2d99b16b5c4`

Apply against the base commit:

    git apply redox-usb-group-a.patch

#!/usr/bin/bash
# A failed request fails the script (qubes.PostInstall reports it).
set -e
# What a Redox qube tells dom0 about itself (Linux: 10-qubes-core-agent-features.sh).
# os: sent as uname -s; dom0 keeps only the names it knows. Updates are by image rebuild,
# so no qubes-update-check service is offered.
qvm-features-request qrexec=1 vmexec=1 os="$(uname -s)" os-distribution=redox \
    os-version="$(uname -r)" qubes-agent-version=4.3
[ -x /usr/bin/qubes-gui ] && qvm-features-request gui=1
qvm-features-request supported-service.updates-proxy-setup=1
# xen-balloon reports memory/meminfo for qmemman, as Linux's meminfo-writer (r11).
[ -x /usr/bin/xen-balloon ] && qvm-features-request supported-service.meminfo-writer=1
for f in /etc/qubes-rpc/*; do
    qvm-features-request "supported-rpc.${f##*/}=1"
done

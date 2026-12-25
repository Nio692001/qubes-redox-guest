#!/bin/bash
# post-install-test.sh: qubes.PostInstall must fail when a post-install script or the
# commit fails, and still commit. Runs on any host with bash; fakes the tools.
set -u
here=$(cd "$(dirname "$0")/.." && pwd); f=0
ck() { echo "$2 $1"; [ "$2" = PASS ] || f=$((f+1)); }
run() { # $1 = script exit code, $2 = commit exit code -> prints "rc committed?"
  local w; w=$(mktemp -d) && [ -n "$w" ] && [ -d "$w" ] || { echo "mktemp failed" >&2; exit 2; }
  mkdir -p "$w/post-install.d" "$w/bin"
  printf '#!/bin/bash\nexit %s\n' "$1" > "$w/post-install.d/10-x.sh"
  printf '#!/bin/bash\ntouch %s/committed\nexit %s\n' "$w" "$2" > "$w/bin/qvm-features-request"; chmod +x "$w/bin/qvm-features-request"
  sed -e "s#/etc/qubes/post-install.d#$w/post-install.d#" -e "s#/usr/bin/qvm-features-request#$w/bin/qvm-features-request#" -e "s#/usr/bin/bash#/bin/bash#" \
    "$here/qubes.PostInstall" > "$w/pi"
  bash "$w/pi" >/dev/null 2>&1; local rc=$?
  echo "$rc $([ -e "$w/committed" ] && echo yes || echo no)"; rm -rf "$w"
}
[ "$(run 0 0)" = "0 yes" ] && ck all-ok PASS || ck all-ok FAIL
[ "$(run 1 0 | cut -d' ' -f1)" != 0 ] && [ "$(run 1 0 | cut -d' ' -f2)" = yes ] && ck script-failure-reported-and-committed PASS || ck script-failure-reported-and-committed FAIL
[ "$(run 0 1 | cut -d' ' -f1)" != 0 ] && ck commit-failure-reported PASS || ck commit-failure-reported FAIL
# The real core script with set -e: a failing middle request must fail the script.
core() { # $1 = which call (1-based) fails -> exit code of the real script
  local w; w=$(mktemp -d) && [ -n "$w" ] && [ -d "$w" ] || { echo "mktemp failed" >&2; exit 2; }
  mkdir -p "$w/bin" "$w/rpc"; touch "$w/rpc/qubes.A" "$w/rpc/qubes.B"
  printf '#!/bin/bash\nn=$(( $(cat %s/n 2>/dev/null || echo 0) + 1 )); echo $n > %s/n; [ $n != %s ]\n' "$w" "$w" "$1" > "$w/bin/qvm-features-request"
  chmod +x "$w/bin/qvm-features-request"
  sed -e "s#/etc/qubes-rpc/#$w/rpc/#g" -e "s#/usr/bin/bash#/bin/bash#" "$here/post-install.d/10-qubes-core-agent-features.sh" > "$w/core.sh"
  PATH="$w/bin:$PATH" bash "$w/core.sh" >/dev/null 2>&1; local rc=$?; rm -rf "$w"; echo $rc
}
[ "$(core 0)" = 0 ] && ck core-all-ok PASS || ck core-all-ok FAIL
[ "$(core 2)" != 0 ] && ck core-middle-failure-fails PASS || ck core-middle-failure-fails FAIL
echo "SUMMARY $f fail"; [ $f = 0 ]

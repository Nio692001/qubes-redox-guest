#!/bin/bash
# install-overlay.sh: verify SHA256SUMS and install modular Redox Qubes components cleanly.
set -u

DRY_RUN=0
ROOT_DIR=""
COMPONENTS="kernel,agents,gui,usb"
INSTALL_PVH_DOM0=0

usage() {
  echo "usage: $0 [--dry-run] [--root DIR] [--components kernel,agents,gui,usb[,pvh]] [--install-pvh-dom0]"
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --root)
      [ "$#" -ge 2 ] || { usage >&2; exit 2; }
      ROOT_DIR="$2"
      shift 2
      ;;
    --components)
      [ "$#" -ge 2 ] || { usage >&2; exit 2; }
      COMPONENTS="$2"
      shift 2
      ;;
    --install-pvh-dom0)
      INSTALL_PVH_DOM0=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
cd "$SCRIPT_DIR" || exit 1

[ -f SHA256SUMS ] || { echo "FAIL: missing SHA256SUMS in $SCRIPT_DIR" >&2; exit 1; }
sha256sum -c SHA256SUMS || { echo "FAIL: SHA256SUMS verification failed" >&2; exit 1; }

SELECTED_TARS=""
if [ "$INSTALL_PVH_DOM0" = 1 ]; then
  SELECTED_TARS=" redox-pvh-loader-29bc072.tar"
else
  if [ "$COMPONENTS" = "all" ]; then
    COMPONENTS="kernel,agents,gui,usb,pvh"
  fi
  OLD_IFS="$IFS"
  IFS=','
  for comp in $COMPONENTS; do
    case "$comp" in
      kernel) f="qubes-redox-kernel-80e18e9f.tar" ;;
      agents) f="qubes-redox-agents-f8ce40b5.tar" ;;
      gui)    f="qubes-redox-gui-f8ce40b5.tar" ;;
      usb)    f="qubes-redox-usb-4e6caaca.tar" ;;
      pvh)    f="redox-pvh-loader-29bc072.tar" ;;
      "")     continue ;;
      *)
        echo "FAIL: unknown component: $comp" >&2
        IFS="$OLD_IFS"
        exit 2
        ;;
    esac
    [ -f "$f" ] || { echo "FAIL: missing archive $f" >&2; IFS="$OLD_IFS"; exit 1; }
    SELECTED_TARS="$SELECTED_TARS $f"
  done
  IFS="$OLD_IFS"
fi

[ -n "${SELECTED_TARS# }" ] || { echo "FAIL: no components selected" >&2; exit 2; }

for f in $SELECTED_TARS; do
  [ -f "$f" ] || { echo "FAIL: missing archive $f" >&2; exit 1; }
  if tar -tvf "$f" | grep -q '^[lh]'; then
    echo "FAIL: symlink or hardlink present in $f" >&2
    exit 1
  fi
  members=$(tar -tf "$f") || { echo "FAIL: cannot list $f" >&2; exit 1; }
  while IFS= read -r m; do
    [ -z "$m" ] && continue
    case "$m" in
      /*|..|../*|*/..|*/../*)
        echo "FAIL: unsafe tar path $m in $f" >&2
        exit 1
        ;;
    esac
  done <<MEM
$members
MEM
done

if [ "$DRY_RUN" = 1 ]; then
  echo "PASS DRY-RUN: checksums and safe archive paths verified for:$SELECTED_TARS"
  exit 0
fi

if [ "$INSTALL_PVH_DOM0" = 1 ] && [ -z "$ROOT_DIR" ]; then
  tar -xf "redox-pvh-loader-29bc072.tar" -C / || { echo "FAIL: extracting redox-pvh-loader-29bc072.tar to /" >&2; exit 1; }
  echo "Installed redox-pvh-2 to /var/lib/qubes/vm-kernels/redox-pvh-2"
  exit 0
fi

[ -n "$ROOT_DIR" ] || { echo "FAIL: --root DIR is required unless --dry-run or --install-pvh-dom0 is set" >&2; exit 2; }
mkdir -p "$ROOT_DIR" || { echo "FAIL: cannot create $ROOT_DIR" >&2; exit 1; }

for f in $SELECTED_TARS; do
  tar -xf "$f" -C "$ROOT_DIR" || { echo "FAIL: extracting $f into $ROOT_DIR" >&2; exit 1; }
done

echo "PASS: extracted$SELECTED_TARS into $ROOT_DIR"

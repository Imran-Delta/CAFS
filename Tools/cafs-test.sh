#!/usr/bin/env bash
# cafs-test.sh — one entry point for CAFS tests (CI and local).
#
#   cafs-test.sh                       build, unit tests, then mk/put/ck on a scratch image (no privileges)
#   cafs-test.sh --device /dev/sdXN    ALSO run mk/put/ck on a real partition. The partition is DESTROYED.
#
# Options (device mode):
#   --yes            skip the typed confirmation (the checks below still apply)
#   --restore-swap   if the partition was swap, run `mkswap` again afterwards with its old label/UUID
#   -h, --help
#
# cafs runs as YOU, not root: a temporary ACL gives your user rw on the partition,
# then removes it. Needs `setfacl` (package: acl) and sudo, unless you already have access.
#
# This script refuses: mounted or swap-active devices, devices with partitions or
# holders (LUKS/LVM/md), and anything blkid identifies as other than swap.
# The engine itself only refuses a device in use; it does not look at what is on it.
set -euo pipefail

if [[ -t 1 ]]; then B=$'\e[1;36m'; Y=$'\e[33m'; R=$'\e[1;31m'; Z=$'\e[0m'; else B= Y= R= Z=; fi
usage() { sed -n '2,/^set -e/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }
die() { echo "${R}cafs-test:${Z} $*" >&2; exit 1; }

DEV= YES=0 RESTORE=0
while (($#)); do
  case $1 in
    --device) DEV=${2:-}; shift 2 || die "--device needs a path" ;;
    --yes) YES=1; shift ;;
    --restore-swap) RESTORE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option: $1 (see --help)" ;;
  esac
done

HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
cd "$HERE/../Src"

IMG= ACL=0
cleanup() {
  [[ -n $IMG ]] && rm -f "$IMG"
  if ((ACL)); then sudo setfacl -x "u:$(id -un)" "$DEV" 2>/dev/null || true; fi
}
trap cleanup EXIT

cafs() { cargo run --release --quiet --bin cafs -- "$@"; }
round_trip() { cafs mk "$1" --yes; cafs put "$1" 4; cafs ck "$1"; }

echo "${B}== build and unit tests${Z}"
cargo build --release
cargo test --release

echo "${B}== image: mk, put, ck${Z}"
IMG=$(mktemp)
truncate -s 64M "$IMG"
round_trip "$IMG"

[[ -z $DEV ]] && exit 0

echo; echo "${B}== device mode: $DEV${Z}"
[[ -b $DEV ]] || die "$DEV is not a block device"
command -v blkid >/dev/null || die "blkid not found on PATH; refusing without it"
command -v lsblk >/dev/null || die "lsblk not found; refusing without it"
if command -v swapon >/dev/null && swapon --show=NAME --noheadings 2>/dev/null | grep -qxF "$DEV"; then
  die "$DEV is active swap. Run: sudo swapoff $DEV"
fi
if findmnt -rn -S "$DEV" >/dev/null 2>&1 || grep -q "^$DEV " /proc/mounts; then
  die "$DEV is mounted"
fi
CHILDREN=$(lsblk -nro NAME "$DEV") || die "lsblk failed on $DEV"
(($(wc -l <<<"$CHILDREN") == 1)) || die "$DEV has partitions or holders"

if [[ ! -r $DEV || ! -w $DEV ]]; then
  command -v setfacl >/dev/null || die "no rw access to $DEV and setfacl is missing (install acl, or add yourself to the disk group)"
  sudo setfacl -m "u:$(id -un):rw" "$DEV"; ACL=1
fi

# Read the device itself, not udev's cache. blkid: 0 = found something, 2 = found nothing.
set +e; PROBE=$(blkid -p -o export "$DEV" 2>/dev/null); RC=$?; set -e
((RC == 0 || RC == 2)) || die "blkid could not identify $DEV (exit $RC)"
FSTYPE= PTTYPE= LABEL= UUID=
while IFS='=' read -r k v; do
  case $k in TYPE) FSTYPE=$v ;; PTTYPE) PTTYPE=$v ;; LABEL) LABEL=$v ;; UUID) UUID=$v ;; esac
done <<<"$PROBE"
[[ -z $PTTYPE ]] || die "$DEV has a $PTTYPE partition table"
[[ -z $FSTYPE || $FSTYPE == swap ]] || die "$DEV holds $FSTYPE. If you mean it, wipe it first: sudo wipefs -a $DEV"

lsblk -o NAME,SIZE,TYPE,FSTYPE,LABEL "$DEV" || true
if ((!YES)); then
  echo; echo "${R}Everything on $DEV will be overwritten.${Z}"
  read -r -p "Type the device path to continue: " ans
  [[ $ans == "$DEV" ]] || die "confirmation did not match; nothing was touched"
fi

set +e; (set -e; round_trip "$DEV"); RC=$?; set -e

if [[ $FSTYPE == swap ]]; then
  if ((RESTORE)); then
    echo "${Y}restoring swap on $DEV (label='$LABEL' uuid=$UUID)${Z}"
    args=(); [[ -n $LABEL ]] && args+=(-L "$LABEL"); [[ -n $UUID ]] && args+=(-U "$UUID")
    sudo mkswap "${args[@]}" "$DEV"
  else
    echo "${Y}$DEV was swap and now holds a CAFS test volume. To get it back: sudo mkswap -L '$LABEL' -U $UUID $DEV${Z}"
  fi
fi
exit $RC

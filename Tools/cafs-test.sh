#!/usr/bin/env bash
# cafs-test.sh — run every CAFS test with one command.
#
#   cafs-test.sh                  on a scratch image, deleted afterwards (what CI runs)
#   cafs-test.sh disk.img         on your own image (created if missing, OVERWRITTEN)
#   cafs-test.sh /dev/sdXN        on a partition (DESTROYED)
#
# Steps: build, unit tests, mk, put, ck, then mount, copy in, rename, remount,
# compare, ck. The mount steps are skipped where FUSE is missing (e.g. Termux).
#
#   --file PATH      copy this file through the mount (default: 16 MiB of random data)
#   --size MiB       image size (default: 64, or what --file needs)
#   --yes            do not ask before overwriting
#   --restore-swap   if the partition was swap, run mkswap again afterwards
#   -v, --verbose    show the output of every step
#   -h, --help
#
# On a partition, cafs runs as YOU: a temporary ACL gives your user rw (needs sudo
# and `setfacl`). The script refuses targets that are mounted, swap-active, have
# partitions or holders, or hold a filesystem other than swap. The engine itself
# does not look at what is on a target, so this check is the script's job.
set -euo pipefail

if [[ -t 1 ]]; then B=$'\e[1m'; G=$'\e[32m'; Y=$'\e[33m'; R=$'\e[1;31m'; Z=$'\e[0m'; else B= G= Y= R= Z=; fi
usage() { sed -n '2,/^set -e/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; }
die() { echo "${R}cafs-test:${Z} $*" >&2; exit 2; }

TARGET= FILE= SIZE= YES=0 RESTORE=0 VERBOSE=0
while (($#)); do
  case $1 in
    --file) FILE=${2:-}; shift 2 || die "--file needs a path" ;;
    --size) SIZE=${2:-}; shift 2 || die "--size needs a number" ;;
    --yes) YES=1; shift ;;
    --restore-swap) RESTORE=1; shift ;;
    -v|--verbose) VERBOSE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    -*) die "unknown option: $1 (see --help)" ;;
    *) [[ -z $TARGET ]] || die "only one target"; TARGET=$1; shift ;;
  esac
done
[[ -z $SIZE || $SIZE =~ ^[0-9]+$ ]] || die "--size is a number of MiB"
[[ -z $TARGET || $TARGET == /* ]] || TARGET=$PWD/$TARGET
[[ -z $FILE || $FILE == /* ]] || FILE=$PWD/$FILE
[[ -z $FILE || -f $FILE ]] || die "no such file: $FILE"

SRC=$(cd "$(dirname "${BASH_SOURCE[0]}")/../Src" && pwd)
WORK=$(mktemp -d)
LOG=$WORK/step.log MLOG=$WORK/mount.log MNT=$WORK/mnt
mkdir "$MNT"
MPID= ACL=0 WROTE=0 KIND= FSTYPE= PTTYPE= LABEL= UUID=
FUSERMOUNT=$(command -v fusermount3 || command -v fusermount || true)

cleanup() {
  if [[ -n $MPID ]]; then "$FUSERMOUNT" -u "$MNT" 2>/dev/null || kill "$MPID" 2>/dev/null || true; wait "$MPID" 2>/dev/null || true; fi
  if ((WROTE)) && [[ $FSTYPE == swap ]]; then
    local args=()
    [[ -n $LABEL ]] && args+=(-L "$LABEL")
    [[ -n $UUID ]] && args+=(-U "$UUID")
    if ((RESTORE)); then
      echo "${Y}restoring swap on $TARGET${Z}"
      sudo mkswap "${args[@]}" "$TARGET" >/dev/null || echo "${R}mkswap failed:${Z} sudo mkswap ${args[*]} $TARGET"
    else
      echo "${Y}$TARGET was swap. To get it back: sudo mkswap ${args[*]} $TARGET${Z}"
    fi
  fi
  ((ACL)) && sudo setfacl -x "u:$(id -un)" "$TARGET" 2>/dev/null
  # Never delete under a live mount.
  grep -q " $MNT " /proc/mounts 2>/dev/null || rm -rf "$WORK"
}
trap cleanup EXIT

# ---------------------------------------------------------------- target
NEED=28 # 8 table + 4 put + 16 spare
if [[ -n $FILE ]]; then NEED=$((NEED + ($(stat -c %s "$FILE") >> 20) + 1)); else NEED=$((NEED + 16)); fi

probe() { # what is on the target now? blkid: 0 = something, 2 = nothing
  local out rc=0 k v
  out=$(blkid -p -o export "$TARGET" 2>/dev/null) || rc=$?
  ((rc == 0 || rc == 2)) || die "blkid could not identify $TARGET (exit $rc)"
  while IFS='=' read -r k v; do
    case $k in TYPE) FSTYPE=$v ;; PTTYPE) PTTYPE=$v ;; LABEL) LABEL=$v ;; UUID) UUID=$v ;; esac
  done <<<"$out"
  [[ -z $PTTYPE ]] || die "$TARGET has a $PTTYPE partition table"
  [[ -z $FSTYPE || $FSTYPE == swap ]] || die "$TARGET holds $FSTYPE. If you mean it, wipe it first: wipefs -a $TARGET"
}

confirm() {
  ((YES)) && return 0
  local ans
  echo "${R}Everything on $TARGET will be overwritten.${Z}"
  read -r -p "Type yes to continue: " ans && [[ $ans == yes ]] || die "not confirmed; nothing was touched"
}

if [[ -b $TARGET ]]; then
  KIND=partition
  for tool in blkid lsblk findmnt; do command -v $tool >/dev/null || die "$tool not found; refusing without it"; done
  if command -v swapon >/dev/null && swapon --show=NAME --noheadings 2>/dev/null | grep -qxF "$TARGET"; then
    die "$TARGET is active swap. Run: sudo swapoff $TARGET"
  fi
  if findmnt -rn -S "$TARGET" >/dev/null 2>&1; then die "$TARGET is mounted"; fi
  children=$(lsblk -nro NAME "$TARGET") || die "lsblk failed on $TARGET"
  (($(wc -l <<<"$children") == 1)) || die "$TARGET has partitions or holders"
  if [[ ! -r $TARGET || ! -w $TARGET ]]; then
    command -v setfacl >/dev/null || die "no rw access to $TARGET and setfacl is missing (package: acl)"
    sudo setfacl -m "u:$(id -un):rw" "$TARGET"; ACL=1
  fi
  probe
  have=$(($(lsblk -bdno SIZE "$TARGET") >> 20))
  ((have >= NEED)) || die "$TARGET is $have MiB; this run needs $NEED"
  lsblk -o NAME,SIZE,TYPE,FSTYPE,LABEL "$TARGET"
  confirm
  SHOWN="$have MiB"
else
  KIND=image
  [[ -n $TARGET ]] || { KIND="scratch image"; TARGET=$WORK/scratch.img; }
  [[ $TARGET == *.img ]] || die "a target is a block device or a path ending in .img"
  have=0
  if [[ -e $TARGET ]]; then
    [[ -f $TARGET ]] || die "$TARGET is not a file"
    have=$(($(stat -c %s "$TARGET") >> 20))
    if [[ -s $TARGET ]]; then
      if command -v blkid >/dev/null; then probe; fi
      confirm
    fi
  fi
  want=${SIZE:-$((have >= NEED ? have : (NEED > 64 ? NEED : 64)))}
  ((want >= NEED)) || die "--size $want is too small; this run needs $NEED MiB"
  free=$(($(df -Pk "$(dirname "$TARGET")" | awk 'NR==2{print $4}') >> 10))
  ((free >= NEED)) || die "only $free MiB free where $TARGET lives; give an image path or partition with $NEED MiB"
  ((want == have)) || truncate -s "${want}M" "$TARGET"
  SHOWN="$want MiB"
fi

# ---------------------------------------------------------------- steps
PASSED=0 SKIPPED=0
step() { # step NAME command...
  local name=$1 t0=$SECONDS ok=1
  shift
  printf '  %-22s' "$name"
  if ((VERBOSE)); then echo; "$@" || ok=0; printf '  %-22s' "$name"; else "$@" >"$LOG" 2>&1 || ok=0; fi
  if ((ok)); then PASSED=$((PASSED + 1)); echo "${G}ok${Z}  $((SECONDS - t0))s"; return; fi
  echo "${R}FAIL${Z}"
  if ((!VERBOSE)); then tail -n 30 "$LOG"; fi
  [[ -s $MLOG ]] && { echo "--- mount log"; tail -n 10 "$MLOG"; }
  echo "${R}FAILED at: $name${Z}  ($PASSED ok before it; -v shows all output)"
  exit 1
}
skip() { SKIPPED=$((SKIPPED + 1)); printf '  %-22s%s\n' "$1" "${Y}skip${Z}  $2"; }

BIN=${CARGO_TARGET_DIR:-$SRC/target}/release/cafs
mk() { WROTE=1; "$BIN" mk "$TARGET" --yes; }
# `mount` returns once the daemon is up. It is waited for after unmounting,
# because it holds the device until it has exited.
mount_up() {
  "$BIN" mount "$TARGET" "$MNT" >"$MLOG" 2>&1 || return 1
  MPID=$("$BIN" query "$MNT" stat pid | cut -d= -f2)
}
mount_down() {
  "$FUSERMOUNT" -u "$MNT" || return 1
  local i
  for ((i = 0; i < 100; i++)); do
    kill -0 "$MPID" 2>/dev/null || return 0
    sleep 0.1
  done
  echo "daemon $MPID did not exit"; return 1
}
query_ram() {
  "$BIN" query "$MNT" files | grep -q renamed &&
    "$BIN" query "$MNT" stat && "$BIN" query "$MNT" free &&
    "$BIN" query "$MNT" layout | grep -q '^store_root_block=' &&
    "$BIN" query "$MNT" raw 0 8 | grep -q "43 41 46 53"
}
copy_and_rename() { cp "$FILE" "$MNT/copied" && mv "$MNT/copied" "$MNT/renamed"; }
remount_and_compare() { mount_down && mount_up && cmp "$FILE" "$MNT/renamed" && mount_down; }

echo "${B}CAFS test: $KIND $TARGET ($SHOWN)${Z}"
cd "$SRC"
step "build" cargo build --release
step "unit tests" cargo test --release
step "mk" mk
step "put 4 MiB" "$BIN" put "$TARGET" 4
step "ck" "$BIN" ck "$TARGET"

why=
if [[ $(uname -o) != GNU/Linux ]]; then why="needs Linux (not $(uname -o))"
elif [[ ! -r /dev/fuse || ! -w /dev/fuse ]]; then why="no access to /dev/fuse"
elif [[ -z $FUSERMOUNT ]]; then why="fusermount not installed"
fi
if [[ -n $why ]]; then
  skip "mount tests" "$why"
else
  [[ -n $FILE ]] || { FILE=$WORK/sample.bin; head -c 16M /dev/urandom >"$FILE"; }
  step "mount" mount_up
  step "copy in + rename" copy_and_rename
  step "query" query_ram
  step "remount + compare" remount_and_compare
  step "ck after mount" "$BIN" ck "$TARGET"
fi

echo "${G}${B}PASS${Z}  $PASSED ok, $SKIPPED skipped"

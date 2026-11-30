#!/usr/bin/env bash
# tools/samba_share.sh - a Samba share set up like the share of a home NAS, for tests only
# (SPEC.md §4.2 test list "SMB shares", §9.6 "Folder check", §17.3).
#
# Many users keep their photos on a home NAS, which runs Samba. The test host has no NAS and must
# not reach one, so it serves a share of its own: a throwaway KVM guest (an Ubuntu kernel, busybox
# and Ubuntu's Samba, nothing installed on the host) with a share on a btrfs volume, the file
# system that such a NAS uses by default. The share has what such a NAS shows to a Mac: Apple's
# extensions (vfs_fruit: OS_X_SERVER, UNIX_SUPPORT, FILE_IDS), extended attributes of files as
# named streams (streams_xattr), modification times to the nanosecond. Windows access lists are
# kept as Samba keeps them (acl_xattr); a NAS can keep them with a module of its own, and that
# part is not the same server. The settings are printed below ("the server").
#
# Usage: tools/samba_share.sh [--cache DIR] [--port N] [--log DIR] -- COMMAND [ARGS...]
#   --cache DIR  where the packages of the guest are kept between runs (default
#                ${XDG_CACHE_HOME:-~/.cache}/fasttagger-samba); they are downloaded with
#                apt-get download the first time, and never installed
#   --port N     the port of this host's loopback where the share listens (default: a free one)
#   --log DIR    copy the guest's console and Samba's log there at the end
#
# The share listens on 127.0.0.1 of this host only, through QEMU's user network with restrict=on:
# the guest reaches nothing, and nothing but this host's loopback reaches it. The Windows test VM
# reaches it through a remote forward of its SSH connection (tools/wintest.sh --samba). COMMAND
# runs with these in its environment:
#   FASTTAGGER_SAMBA_ADDRESS   127.0.0.1:PORT
#   FASTTAGGER_SAMBA_SHARE     the name of the share (photos)
#   FASTTAGGER_SAMBA_USER      its account
#   FASTTAGGER_SAMBA_PASSWORD  its password, new and random for this run; it is in no file but
#                              the guest's memory
#   FASTTAGGER_SAMBA_ABOUT     one line: the server, its settings and its file system
# When COMMAND ends, the guest is stopped and its volume deleted: nothing of a test stays.
#
# Needs: qemu-system-x86_64 with KVM (the user in the group kvm), apt-get, dpkg-deb, zstd,
# python3. Exit: COMMAND's status; 2 refused or usage; 3 the guest did not start.
set -euo pipefail

usage() { sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//'; }
die() { echo "samba_share: $*" >&2; exit 2; }

cache=${XDG_CACHE_HOME:-$HOME/.cache}/fasttagger-samba port="" logs=""
while (($#)); do
  case $1 in
    --cache) cache=${2:?--cache needs a folder}; shift 2 ;;
    --port) port=${2:?--port needs a number}; shift 2 ;;
    --log) logs=${2:?--log needs a folder}; shift 2 ;;
    -h | --help) usage; exit 0 ;;
    --) shift; break ;;
    *) die "unknown argument $1 (see --help)" ;;
  esac
done
(($#)) || die "no COMMAND (see --help)"
[[ -z $port || $port =~ ^[1-9][0-9]*$ ]] || die "--port must be a number"
for tool in qemu-system-x86_64 apt-get apt-cache dpkg-deb zstd python3 strings; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is not on PATH"
done
[[ -r /dev/kvm && -w /dev/kvm ]] || die "this account cannot use /dev/kvm"

# ---- the packages --------------------------------------------------------------------------

kernel=$(uname -r)
packages=(samba smbclient btrfs-progs busybox-static)
mkdir -p "$cache/debs"
wanted=$(printf '%s\n' "${packages[@]}" "linux-image-unsigned-$kernel" "linux-modules-$kernel")
if [[ $(cat "$cache/debs/wanted" 2>/dev/null) != "$wanted" ]]; then
  echo "samba_share: downloading the packages of the guest into $cache/debs"
  # Every package that they depend on, also those that this host has: the guest has nothing else.
  mapfile -t names < <(apt-cache depends --recurse --no-recommends --no-suggests --no-conflicts --no-breaks \
    --no-replaces --no-enhances "${packages[@]}" | grep -E '^[a-z0-9]' | sort -u \
    | xargs apt-cache show --no-all-versions 2>/dev/null | sed -n 's/^Package: //p' | sort -u)
  (cd "$cache/debs" && apt-get download "${names[@]}" "linux-image-unsigned-$kernel" "linux-modules-$kernel") \
    >"$cache/download.log" 2>&1 || die "apt-get download failed (see $cache/download.log)"
  printf '%s\n' "$wanted" >"$cache/debs/wanted"
fi

# ---- the guest -----------------------------------------------------------------------------

work=$(mktemp -d "${TMPDIR:-/tmp}/fasttagger-samba.XXXXXX")
root=$work/root
qemu=""
finish() {
  local status=$?
  if [[ -n $qemu ]]; then
    sed -n 's/^FT-SAMBA SESSION /samba_share: a session: /p' "$work/console.log" | tr -d '\r' | sort -u
    kill "$qemu" 2>/dev/null || true
    wait "$qemu" 2>/dev/null || true
  fi
  if [[ -n $logs ]]; then
    mkdir -p "$logs"
    cp "$work/console.log" "$logs/samba-console.log" 2>/dev/null || true
  fi
  # The guest's volume, with whatever a test left on the share, goes with the folder.
  rm -rf -- "$work"
  exit "$status"
}
trap finish EXIT
trap 'exit 130' INT TERM

mkdir -p "$root" "$work/kernel"
for deb in "$cache"/debs/*.deb; do
  case ${deb##*/} in
    linux-image-unsigned-*) dpkg-deb -x "$deb" "$work/kernel" ;;
    linux-modules-*) dpkg-deb -x "$deb" "$work/kernel" ;;
    *) dpkg-deb -x "$deb" "$root" ;;
  esac
done
vmlinuz=$work/kernel/boot/vmlinuz-$kernel
[[ -r $vmlinuz ]] || die "no kernel in the package linux-image-unsigned-$kernel"
# btrfs is a module here, with the modules it needs, in the order of loading.
mkdir -p "$root/modules"
for module in xor raid6_pq libblake2b btrfs; do
  found=$(find "$work/kernel/usr/lib/modules/$kernel" -name "$module.ko.zst" | head -n 1)
  [[ -n $found ]] || die "the module $module is not in linux-modules-$kernel"
  zstd -qdf "$found" -o "$root/modules/$module.ko"
done
needs=$(strings "$root/modules/btrfs.ko" | sed -n 's/^depends=//p')
[[ $needs == "libblake2b,raid6_pq,xor" ]] || die "btrfs of $kernel needs other modules than this script loads: $needs"

mkdir -p "$root"/{bin,sbin,proc,sys,dev,tmp,run,etc,volume1,var/lib/samba/private,var/cache/samba,var/log/samba,run/samba}
# Ubuntu's root keeps its programs and libraries in usr/.
for top in bin sbin lib lib64; do
  [[ -e $root/usr/$top && ! -L $root/$top ]] || continue
  cp -a "$root/$top/." "$root/usr/$top/" 2>/dev/null || true
  rm -rf -- "${root:?}/$top"
  ln -s "usr/$top" "$root/$top"
done
[[ -x $root/usr/bin/busybox ]] || die "no busybox in busybox-static"
user=fasttagger
password=$(head -c 18 /dev/urandom | base64 | tr '+/' '-_')
echo "root:x:0:0::/root:/bin/sh" >"$root/etc/passwd"
echo "$user:x:1000:1000::/tmp:/bin/false" >>"$root/etc/passwd"
# Samba wants its guest account to exist, although the share takes no guest.
echo "nobody:x:65534:65534::/nonexistent:/bin/false" >>"$root/etc/passwd"
printf 'root:x:0:\n%s:x:1000:\nnogroup:x:65534:\n' "$user" >"$root/etc/group"
printf 'passwd: files\ngroup: files\nhosts: files\n' >"$root/etc/nsswitch.conf"
printf '127.0.0.1 localhost\n10.0.2.15 ft-samba\n' >"$root/etc/hosts"
umask 077
printf '%s\n%s\n' "$password" "$password" >"$root/etc/share-password"
umask 022
mkdir -p "$root/etc/samba"
# The server. A home NAS serves SMB 2 and 3 by default, with Apple's extensions when they are
# enabled for Macs: vfs_fruit with streams_xattr (fruit:metadata = stream keeps a Mac's extended
# attributes as named streams) and catia for the letters that Windows forbids in names.
cat >"$root/etc/samba/smb.conf" <<'EOF'
[global]
  server role = standalone server
  workgroup = WORKGROUP
  netbios name = FT-SAMBA
  disable netbios = yes
  smb ports = 445
  server min protocol = SMB2_10
  server max protocol = SMB3
  map to guest = Never
  passdb backend = tdbsam
  load printers = no
  printcap name = /dev/null
  disable spoolss = yes
  log level = 1
  log file = /var/log/samba/log.smbd
  max log size = 0
  ea support = yes
  store dos attributes = yes
  vfs objects = acl_xattr catia fruit streams_xattr
  fruit:metadata = stream
  fruit:model = MacSamba
  fruit:posix_rename = yes
  fruit:nfs_aces = no
  map acl inherit = yes
  kernel oplocks = no
  smb2 leases = yes
  durable handles = yes
[photos]
  path = /volume1/photos
  read only = no
  valid users = fasttagger
EOF
cat >"$root/init" <<'EOF'
#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
mount -t proc none /proc
mount -t sysfs none /sys
mount -t devtmpfs none /dev
mkdir -p /dev/shm && mount -t tmpfs -o mode=1777 none /dev/shm
mount -t tmpfs -o mode=1777 none /tmp
fail() { echo "FT-SAMBA FAILED: $*"; poweroff -f; }
for m in xor raid6_pq libblake2b btrfs; do insmod /modules/$m.ko || fail "module $m"; done
mkfs.btrfs -q -f -L volume1 /dev/vda >/dev/null || fail "mkfs.btrfs"
mount -t btrfs /dev/vda /volume1 || fail "mount"
mkdir -p /volume1/photos && chown 1000:1000 /volume1/photos && chmod 0770 /volume1/photos
ip link set lo up
ip link set eth0 up
ip addr add 10.0.2.15/24 dev eth0
hostname ft-samba
smbpasswd -s -a fasttagger </etc/share-password >/dev/null || fail "smbpasswd"
smbd -D || fail "smbd"
# Ready when the account lists the share over SMB 3.
for i in $(seq 100); do
  smbclient -m SMB3 -U "fasttagger%$(head -n 1 /etc/share-password)" //127.0.0.1/photos -c ls >/dev/null 2>&1 && break
  if [ "$i" = 100 ]; then
    smbclient -m SMB3 -U "fasttagger%$(head -n 1 /etc/share-password)" //127.0.0.1/photos -c ls 2>&1 | tail -n 5
    tail -n 30 /var/log/samba/log.smbd
    fail "the share does not answer"
  fi
  sleep 0.2
done
rm /etc/share-password
echo "FT-SAMBA ABOUT Samba $(smbd -V | sed 's/^Version //'), vfs objects $(sed -n 's/^ *vfs objects = //p' /etc/samba/smb.conf), fruit:metadata stream, SMB2_10 to SMB3, on btrfs ($(btrfs --version | head -n 1)) of kernel $(uname -r)"
echo "FT-SAMBA READY"
# The sessions of the clients as they change: the protocol, its encryption and its signing.
last=""
while :; do
  now=$(smbstatus -b 2>/dev/null | grep -E '^[0-9]+ ' | sed 's/^[0-9]* *//')
  [ "$now" != "$last" ] && echo "$now" | sed 's/^/FT-SAMBA SESSION /'
  last=$now
  sleep 5
done
EOF
chmod 0755 "$root/init"

# The initramfs: a cpio archive of the folder (newc), as the kernel takes it.
python3 -I - "$work/initrd.img" "$root" <<'EOF'
import os, stat, sys
out, top = sys.argv[1:3]
with open(out, "wb") as f:
    number = 0
    def add(name, mode, data=b""):
        global number
        number += 1
        raw = name.encode() + b"\0"
        head = "070701" + "".join("%08x" % v for v in (number, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(raw), 0))
        f.write(head.encode() + raw)
        f.write(b"\0" * (-f.tell() % 4))
        f.write(data)
        f.write(b"\0" * (-f.tell() % 4))
    for folder, folders, files in os.walk(top):
        if folder != top:
            add(os.path.relpath(folder, top), stat.S_IFDIR | 0o755)
        for name in folders + files:
            path = os.path.join(folder, name)
            relative = os.path.relpath(path, top)
            if os.path.islink(path):
                add(relative, stat.S_IFLNK | 0o777, os.readlink(path).encode())
            elif os.path.isfile(path):
                mode = os.stat(path).st_mode & 0o7777
                with open(path, "rb") as source:
                    add(relative, stat.S_IFREG | mode, source.read())
    add("TRAILER!!!", 0)
EOF
rm -rf -- "$root"

if [[ -z $port ]]; then
  port=$(python3 -I -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
fi
truncate -s 4G "$work/volume.img"
qemu-system-x86_64 -enable-kvm -cpu host -smp 2 -m 3G -nographic -no-reboot \
  -kernel "$vmlinuz" -initrd "$work/initrd.img" \
  -append "console=ttyS0 quiet loglevel=3 panic=-1 rdinit=/init" \
  -drive "file=$work/volume.img,format=raw,if=virtio,cache=unsafe" \
  -netdev "user,id=n0,restrict=on,hostfwd=tcp:127.0.0.1:$port-:445" -device virtio-net-pci,netdev=n0 \
  </dev/null >"$work/console.log" 2>&1 &
qemu=$!
for _ in $(seq 240); do
  grep -q -e '^FT-SAMBA READY' -e '^FT-SAMBA FAILED' "$work/console.log" 2>/dev/null && break
  kill -0 "$qemu" 2>/dev/null || break
  sleep 0.5
done
if ! grep -q '^FT-SAMBA READY' "$work/console.log" 2>/dev/null; then
  echo "samba_share: the guest did not start:" >&2
  tail -n 20 "$work/console.log" >&2
  exit 3
fi
about=$(sed -n 's/^FT-SAMBA ABOUT //p' "$work/console.log" | tr -d '\r')
echo "samba_share: the server: $about; listening on 127.0.0.1:$port"

status=0
FASTTAGGER_SAMBA_ADDRESS=127.0.0.1:$port FASTTAGGER_SAMBA_SHARE=photos FASTTAGGER_SAMBA_USER=$user \
  FASTTAGGER_SAMBA_PASSWORD=$password FASTTAGGER_SAMBA_ABOUT=$about "$@" || status=$?
exit "$status"

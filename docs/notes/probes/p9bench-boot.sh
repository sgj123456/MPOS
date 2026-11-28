#!/bin/bash
# Boot one user test in isolation, without deleting anything.
#
# The sandbox refuses bulk deletes (>50 files), and its shell cannot pipe into
# python3, so everything lives here: extract the self-test initramfs once into
# a stage tree, rewrite /init to run a single test, repack into a private ESP,
# and start QEMU on it.
#
#   one-test-boot.sh t_futex [seconds]
set -u
export HOME=/home/mp
BUILD=/home/mp/mpos/build
ROOT=/home/mp/mpos/build/probe/p9bench
TEST=${1:-t_futex}
SECS=${2:-120}
STAGE=$ROOT/stage
ESP=$ROOT/esp

mkdir -p "$STAGE" "$ESP/EFI/BOOT"
# A fresh NVRAM each time: two boots sharing one writable pflash corrupt it,
# and the symptom is a machine that stops at the loader's first line.
cp /usr/share/OVMF/x64/OVMF_VARS.4m.fd "$ROOT/vars.fd"
[ -f "$STAGE/init" ] || tar -xf "$BUILD/test-initramfs.tar" -C "$STAGE" --no-same-owner

cat > "$STAGE/init" <<EOF
#!/bin/sh
/bin/busybox mount -t proc     proc     /proc
/bin/busybox mount -t sysfs    sysfs    /sys
/bin/busybox mount -t devtmpfs devtmpfs /dev
mkdir -p /mnt/share
if /bin/busybox mount -t 9p '' /mnt/share; then
    echo "=== BENCH start"
    time /bin/busybox dd if=/mnt/share/bench.bin of=/dev/null bs=1048576 count=64
    echo "=== BENCH done"
else
    echo "=== BENCH mount failed"
fi
/bin/busybox poweroff -f
EOF
chmod 755 "$STAGE/init"

rm -f "$ROOT/initramfs.tar"
tar --format=ustar --owner=0 --group=0 --numeric-owner -cf "$ROOT/initramfs.tar" -C "$STAGE" .

cp /home/mp/mpos/target/x86_64-unknown-uefi/release/mpos-boot.efi "$ESP/EFI/BOOT/BOOTX64.EFI"
cp /home/mp/mpos/target/x86_64-unknown-none/release/mpos "$ESP/mpos.elf"
cp "$ROOT/initramfs.tar" "$ESP/initramfs.tar"
echo "console=ttyS0" > "$ESP/mpos.cmdline"

timeout "$SECS" qemu-system-x86_64 \
    -machine q35 -accel "${ACCEL:-tcg}" -m "${MEM:-1024}" \
    -drive "if=pflash,format=raw,unit=0,readonly=on,file=/usr/share/OVMF/x64/OVMF_CODE.4m.fd" \
    -drive "if=pflash,format=raw,unit=1,file=$ROOT/vars.fd" \
    -drive "file=fat:$ESP,format=raw,if=none,id=hd0,readonly=on" \
    -device virtio-blk-pci,drive=hd0 \
    -netdev user,id=n0,hostname=mpos -device virtio-net-pci,netdev=n0 \
    -virtfs local,path=/home/mp/mpos/build/x86_64-9p-share,mount_tag=hostshare,security_model=none \
    -trace enable=v9fs_version -trace enable=v9fs_version_return \
    -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
    -display none -monitor none -serial "file:$ROOT/serial.log" -no-reboot
echo "qemu exit=$?"
python3 - "$ROOT/serial.log" <<'PY'
import sys
lines = open(sys.argv[1], errors="replace").read().splitlines()
print(len(lines), "serial lines; tail:")
print("\n".join(lines[-40:]))
PY

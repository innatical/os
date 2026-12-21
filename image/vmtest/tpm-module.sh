#!/bin/sh
# Debian's arm64 kernel lacks tpm_tis, the only TPM QEMU's arm64 virt machine offers.
# Builds it for KVER and signs it with the test module key the VM's db trusts.
set -eux
kver=$1
upstream=$(echo "$kver" | sed 's/+.*//')
apt-get update -qq >/dev/null
apt-get install -y -qq --no-install-recommends "linux-headers-$kver" gcc make curl ca-certificates >/dev/null
mkdir -p /build && cd /build
for f in tpm_tis.c tpm.h tpm_tis_core.h; do
  curl -sfL "https://raw.githubusercontent.com/gregkh/linux/v$upstream/drivers/char/tpm/$f" -o "$f"
done
echo 'obj-m := tpm_tis.o' > Kbuild
make -s -C "/lib/modules/$kver/build" M=/build modules
sign=$(ls /usr/lib/linux-kbuild-*/scripts/sign-file | head -1)
"$sign" sha256 /keys/modsign.key /keys/modsign.pem tpm_tis.ko
cp tpm_tis.ko /work/

#!/bin/sh
# Builds arm64 EDK2 with Secure Boot and TPM 2.0. Runs in debian:sid with /work mounted.
set -ex
export PYTHON_COMMAND=python3
apt-get update -qq >/dev/null
apt-get install -y -qq --no-install-recommends build-essential git uuid-dev acpica-tools nasm python3 python3-setuptools ca-certificates >/dev/null
cd /work
[ -d edk2 ] || git clone -q --depth 1 --branch edk2-stable202608 https://github.com/tianocore/edk2.git
cd edk2
git submodule update -q --init --depth 1
make -s -C BaseTools -j4 >/dev/null
. ./edksetup.sh >/dev/null
build -q -a AARCH64 -t GCC -b RELEASE -n 4 -p ArmVirtPkg/ArmVirtQemu.dsc \
  -D NETWORK_HTTP_BOOT_ENABLE=FALSE -D NETWORK_TLS_ENABLE=FALSE -D NETWORK_ISCSI_ENABLE=FALSE \
  -D TPM2_ENABLE=TRUE -D TPM2_CONFIG_ENABLE=TRUE -D SECURE_BOOT_ENABLE=TRUE -D CAVIUM_ERRATUM_27456=TRUE \
  -D DEBUG_PRINT_ERROR_LEVEL=0x80000000 \
  --pcd PcdDxeNxMemoryProtectionPolicy=0xC000000000007FD1 --pcd PcdUninstallMemAttrProtocol=TRUE
fv=Build/ArmVirtQemu-AARCH64/RELEASE_GCC/FV
cp $fv/QEMU_EFI.fd /work/code.fd
cp $fv/QEMU_VARS.fd /work/vars.fd
truncate -s 64M /work/code.fd /work/vars.fd

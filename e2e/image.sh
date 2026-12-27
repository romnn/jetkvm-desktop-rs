#!/bin/sh
# `SERVICE=<AppImage of OS Services> e2e/image.sh` makes the image of the computer that the checks
# control: Ubuntu's cloud image with a desktop and a user `test`.
# Everything else comes from the launcher, so a change to a check needs no new image.
set -eu

base=https://cloud-images.ubuntu.com/minimal/releases/noble/release-20261211/ubuntu-24.04-minimal-cloudimg-amd64.img
checksum=998917f30f02a11770923b651ee0b8526b54096b375981b4b3d1fbf232e59b60

here=$(cd "$(dirname "$0")" && pwd)
SERVICE=$(realpath "$SERVICE")
export SERVICE
images=${XDG_CACHE_HOME:-$HOME/.cache}/jetkvm-desktop-e2e
mkdir -p "$images"
work=$(mktemp -d "$images/new.XXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$work"

curl -fsSL -o base.img "$base"
echo "$checksum  base.img" | sha256sum --check --quiet
qemu-img create -q -f qcow2 -b base.img -F qcow2 disk.img 6G

# The cloud image runs this once, as root, at its first start.
mkdir seed
touch seed/meta-data
cat > seed/user-data <<'SETUP'
#!/bin/sh
# Not the console, which hangs up when its login prompt starts.
exec > /dev/ttyS1 2>&1
trap poweroff EXIT
set -eux
export DEBIAN_FRONTEND=noninteractive
# Ubuntu's packages as they were when the cloud image was made, so that this makes the same again.
echo 'APT::Snapshot "20261212T000000Z";' > /etc/apt/apt.conf.d/50snapshot
apt-get -qq update
# The service takes VAAPI, EGL and GLES from the computer, and the check draws with Vulkan.
apt-get -qq install --no-install-recommends \
    dbus-user-session gir1.2-gtk-4.0 libegl1 libgles2 libva-drm2 libva2 mesa-vulkan-drivers \
    python3-gi-cairo sway
useradd --create-home --shell /bin/bash test
echo 'test ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/test
# The console is for the desktop, and no timer catches up during a check on what it missed since.
systemctl disable getty@tty1.service
systemctl mask timers.target
apt-get -qq purge snapd unattended-upgrades
apt-get -qq autoremove --purge
apt-get distclean
# The image needs no seed again, and systemd writes the key that each guest brings only where none is.
touch /etc/cloud/cloud-init.disabled
rm -f /root/.ssh/authorized_keys
fstrim --all
echo 'The image is made.'
SETUP

timeout 1800 qemu-system-x86_64 -accel kvm -cpu host -smp 2 -m 3G -nodefaults -display none \
    -drive file=disk.img,if=virtio,cache=unsafe,discard=unmap \
    -drive file.driver=vvfat,file.dir=seed,file.label=cidata,format=raw,if=virtio,read-only=on \
    -nic user,model=virtio-net-pci -device virtio-rng-pci -serial null -serial file:setup.log
grep -q 'The image is made.' setup.log || { tail -n 40 setup.log; exit 1; }

qemu-img convert -c -O qcow2 -o compression_type=zstd disk.img image.img

# Only an image on which a whole session passed gets its name.
IMAGE=$work/image.img python3 "$here/run.py"
digest=$(sha256sum image.img | cut -d ' ' -f 1)
mv image.img "$images/$digest"
echo "$digest" | tee "$here/sway.digest"

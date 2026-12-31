#!/bin/sh
# `image.sh <desktop>` makes the image of a computer that the checks control, `image.img` in the current
# folder: Ubuntu's cloud image with the packages of that desktop and a user `test`.
# `run.py` calls it when there is no image of this recipe yet.
# Everything else comes from there, so a change to a check needs no new image.
set -eu
packages=$(cat "$(dirname "$0")/desktops/$1.packages")

base=https://cloud-images.ubuntu.com/minimal/releases/noble/release-20261211/ubuntu-24.04-minimal-cloudimg-amd64.img
checksum=998917f30f02a11770923b651ee0b8526b54096b375981b4b3d1fbf232e59b60

setpriv --pdeathsig TERM timeout --verbose 600 curl -fsSL --retry 5 -o base.img "$base"
echo "$checksum  base.img" | sha256sum --check --quiet
qemu-img create -q -f qcow2 -b base.img -F qcow2 disk.img 6G

# The cloud image runs this once, as root, at its first start.
mkdir seed
touch seed/meta-data
printf "#!/bin/sh\npackages='%s'\n" "$packages" > seed/user-data
cat >> seed/user-data <<'SETUP'
# Not the console, which hangs up when its login prompt starts.
exec > /dev/ttyS1 2>&1
trap poweroff EXIT
set -eux
export DEBIAN_FRONTEND=noninteractive
# Ubuntu's packages as they were when the cloud image was made, so that this makes the same again.
echo 'APT::Snapshot "20261212T000000Z";' > /etc/apt/apt.conf.d/50snapshot
# A repository that does not answer would leave older packages in the image.
apt-get -qq --error-on=any update
# The service takes VAAPI, EGL and GLES from the computer, and the check draws with Vulkan.
# The window of the viewer is on a screen of Xvfb, where xdotool presses the keys and Tesseract reads.
apt-get -qq install --no-install-recommends $packages \
    dbus-user-session gir1.2-gtk-4.0 libegl1 libgles2 libva-drm2 libva2 libxkbcommon-x11-0 \
    mesa-vulkan-drivers python3-gi-cairo tesseract-ocr xdotool xvfb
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

# It ends with this script, however that ends.
setpriv --pdeathsig TERM timeout 1800 \
    qemu-system-x86_64 -accel kvm -cpu host -smp 2 -m 3G -nodefaults -display none \
    -drive file=disk.img,if=virtio,cache=unsafe,discard=unmap \
    -drive file.driver=vvfat,file.dir=seed,file.label=cidata,format=raw,if=virtio,read-only=on \
    -nic user,model=virtio-net-pci -device virtio-rng-pci -serial null -serial file:setup.log
if ! grep -q 'The image is made.' setup.log; then
    grep '^E:' setup.log >&2 || tail -n 40 setup.log >&2
    exit 1
fi

qemu-img convert -c -O qcow2 -o compression_type=zstd disk.img image.img

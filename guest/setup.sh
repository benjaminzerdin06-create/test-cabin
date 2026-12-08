#!/bin/bash
# Turns the stock Debian cloud image into the Test Cabin base. Runs once.
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive
apt_install() { apt-get install -qy --no-install-recommends "$@"; }

apt-get update -q
# The cloud kernel has no graphics or input drivers, so use the normal one.
apt_install linux-image-amd64
echo "linux-base linux-base/removing-running-kernel boolean false" | debconf-set-selections
apt-get purge -qy 'linux-image-cloud-amd64' 'linux-image-.*-cloud-amd64'

apt_install xserver-xorg-core xserver-xorg-input-libinput xserver-xorg-legacy \
  xinit xauth x11-xserver-utils x11-utils openbox xterm xdotool dbus-user-session fonts-dejavu-core \
  systemd-zram-generator ca-certificates curl git rsync less nano man-db

# What the apps need to run: browser engines, media codecs, sound and emoji.
apt_install libwebkit2gtk-4.1-0 libayatana-appindicator3-1 chromium at-spi2-core \
  ffmpeg gstreamer1.0-plugins-good gstreamer1.0-libav gstreamer1.0-alsa \
  alsa-utils fonts-noto-color-emoji fonts-liberation
usermod -aG audio,video claude

cat > /etc/X11/Xwrapper.config <<'X'
allowed_users=anybody
needs_root_rights=yes
X

cat > /home/claude/.xinitrc <<'X'
xset s off -dpms
xsetroot -solid '#24303a' -cursor_name left_ptr
exec openbox
X
chown claude:claude /home/claude/.xinitrc

cat > /etc/systemd/system/cabin-desktop.service <<'X'
[Unit]
Description=Test Cabin desktop
After=systemd-user-sessions.service

[Service]
User=claude
PAMName=login
WorkingDirectory=/home/claude
TTYPath=/dev/tty7
StandardInput=tty
StandardOutput=journal
ExecStart=/usr/bin/startx /home/claude/.xinitrc -- :0 vt7 -nolisten tcp
Restart=always
RestartSec=2

[Install]
WantedBy=multi-user.target
X
systemctl enable cabin-desktop.service

# Compressed swap in RAM, so a small VM survives short peaks.
printf '[zram0]\nzram-size = ram / 2\n' > /etc/systemd/zram-generator.conf

# Background jobs would make test results and RAM numbers jumpy.
apt-get purge -qy unattended-upgrades
systemctl disable apt-daily.timer apt-daily-upgrade.timer man-db.timer || true
mkdir -p /etc/systemd/journald.conf.d
printf '[Journal]\nStorage=volatile\nRuntimeMaxUse=16M\n' > /etc/systemd/journald.conf.d/cabin.conf

sed -i 's/^GRUB_TIMEOUT=.*/GRUB_TIMEOUT=0/' /etc/default/grub
update-grub
touch /etc/cloud/cloud-init.disabled
apt-get clean
fstrim -a || true
echo CABIN-SETUP-OK

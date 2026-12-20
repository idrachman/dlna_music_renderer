DLNA Music Renderer for Linux
=============================

A bit-perfect, gapless UPnP/DLNA audio renderer. It appears on your network
as a renderer that control points (music apps on a phone, tablet or
computer) can play to, and it has a settings page in your web browser.

It comes as a package for your system and processor:

  Debian, Ubuntu, Raspberry Pi OS    dlna-music-renderer_<version>-1_<arch>.deb
  Fedora, RHEL, Rocky, Alma,         dlna-music-renderer-<version>-1.<arch>.rpm
  openSUSE

  <arch> is amd64 / x86_64 for most PCs, and arm64 / aarch64 for a 64-bit
  Raspberry Pi or other 64-bit ARM board.


Installing
----------

Debian, Ubuntu, Raspberry Pi OS:

  sudo apt install ./dlna-music-renderer_0.5.1-1_arm64.deb

Fedora, RHEL, Rocky, Alma:

  sudo dnf install ./dlna-music-renderer-0.5.1-1.x86_64.rpm

openSUSE:

  sudo zypper install ./dlna-music-renderer-0.5.1-1.x86_64.rpm

(Use the name of the file you downloaded. The "./" matters: it tells the
package manager to install that file rather than look for a package of
that name online.)

The package installs the renderer for the whole system and starts it
straight away. Open the settings page in a browser to choose the audio
device and name the renderer:

  http://<this machine's address>:49494

What the package does:

- Installs the program as /usr/bin/dlna_music_renderer.

- Creates a system account, dlna-renderer, that the renderer runs as. It is
  not root and cannot log in. It is given access to the sound devices (the
  "audio" group) by the service.

- Installs and enables the system service (daemon) dlna-music-renderer. It
  starts at boot, whether or not anybody logs in, and is restarted if it
  stops.

- On a new installation, creates the settings file
  /etc/dlna_music_renderer/renderer.toml. On an upgrade the existing file is
  kept, with the renderer's name, identity (UUID) and audio settings.

Fedora and other systems running firewalld block the renderer from the
network until you allow it:

  sudo firewall-cmd --permanent --add-service=dlna-music-renderer
  sudo firewall-cmd --reload

That opens TCP 49494 (UPnP and the settings page) and UDP 1900 (discovery).
On Ubuntu with ufw turned on, the same is:

  sudo ufw allow 49494/tcp
  sudo ufw allow 1900/udp

If you change http_port in renderer.toml, open that port instead.


Upgrading
---------

Install the newer package the same way. The renderer is restarted with the
new version, and its settings are kept.


Where the files are
-------------------

  /usr/bin/dlna_music_renderer
      The renderer program.

  /etc/dlna_music_renderer/renderer.toml
      The settings file. The settings page saves its changes here, so you
      seldom need to edit it. To edit it by hand:

        sudo systemctl stop dlna-music-renderer
        sudo nano /etc/dlna_music_renderer/renderer.toml
        sudo systemctl start dlna-music-renderer

  /usr/lib/systemd/system/dlna-music-renderer.service
      The service definition.

  /usr/share/dlna-music-renderer/
      The starting settings file for new installations.

  /usr/share/doc/dlna-music-renderer/README
      This file.


The settings file: renderer.toml
--------------------------------

On the first run, the renderer adds a unique "uuid" and a default
"friendly_name" (the name control points show) to the file. Every renderer
on a network needs its own UUID, so never copy this file to another machine.

  friendly_name   The name control points show. Up to 63 characters.
  uuid            The renderer's permanent identity. Don't edit it. Delete
                  the line and restart to give the renderer a new identity.
  http_port       Port for UPnP and the settings page. Default 49494.
  advertise_ip    Optional. The address to announce on the network, for
                  machines with several network adapters.

  [audio]
  backend         Always "alsa" on Linux.
  output_device   The sound device, such as "hw:CARD=DAC,DEV=0". Leave it
                  out to use the system default device.
  dop             false (default) refuses DSD files; true sends them to the
                  DAC as DoP. A DAC without DoP support plays white noise.

For bit-perfect playback choose a "hw:" device. "plughw:" devices hold the
device exclusively but may convert the sample format, and "default",
"pulse" and "pipewire" go through the system mixer, so they are not
bit-perfect. The settings page labels each device accordingly. To list the
device names the renderer can see:

  sudo -u dlna-renderer dlna_music_renderer --list-devices


Controlling the renderer
------------------------

  systemctl status dlna-music-renderer          is it running?
  sudo systemctl stop dlna-music-renderer       stop it
  sudo systemctl start dlna-music-renderer      start it
  sudo systemctl restart dlna-music-renderer    restart it
  sudo systemctl disable dlna-music-renderer    don't start it at boot
  sudo systemctl enable dlna-music-renderer     start it at boot again
  journalctl -u dlna-music-renderer -f          follow its log

Because the service restarts the renderer whenever it exits, the Shutdown
button on the settings page restarts it too. To keep it stopped, use
"sudo systemctl stop dlna-music-renderer".


Uninstalling
------------

Debian, Ubuntu, Raspberry Pi OS:

  sudo apt remove dlna-music-renderer
      Stops the service and removes the program, but keeps the settings
      in /etc/dlna_music_renderer, so a later reinstall comes back with the
      same name and identity.

  sudo apt purge dlna-music-renderer
      Removes the settings as well.

Fedora, RHEL, Rocky, Alma:      sudo dnf remove dlna-music-renderer
openSUSE:                       sudo zypper remove dlna-music-renderer
      Stops the service and removes the program and its settings.

The package manager lists what it will remove and asks you to confirm.
The dlna-renderer system account is left in place, as is usual for system
accounts; to remove it too:

  sudo userdel dlna-renderer

To start again from scratch (a new identity and default settings), remove
the package including its settings, as above, then install it again.


Copyright 2026 IMD Technology Services, LLC

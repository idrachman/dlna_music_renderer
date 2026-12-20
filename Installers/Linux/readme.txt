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


Which do I need: install or update?
-----------------------------------

Check whether the renderer is already installed:

  Debian, Ubuntu, Raspberry Pi OS:   dpkg -s dlna-music-renderer | grep Version
  Fedora, RHEL, openSUSE:            rpm -q dlna-music-renderer

- "not installed" (or no Version line): follow "First-time installation".
- A version is shown, older than the file you downloaded: follow
  "Updating to a new version".

The command to type is the same in both cases. The difference is what the
package does, and what you do afterwards.

In the examples below, use the name of the file you downloaded. The "./"
matters: it tells the package manager to install that file rather than
look for a package of that name online.


First-time installation
-----------------------

1. Install the package:

     Debian, Ubuntu, Raspberry Pi OS:
       sudo apt install ./dlna-music-renderer_0.5.2-1_arm64.deb

     Fedora, RHEL, Rocky, Alma:
       sudo dnf install ./dlna-music-renderer-0.5.2-1.x86_64.rpm

     openSUSE:
       sudo zypper install ./dlna-music-renderer-0.5.2-1.x86_64.rpm

   The renderer starts straight away, and at every boot from then on.

2. Only if the machine has a firewall turned on, allow the renderer
   through it. This is needed once, not after updates.

     Fedora and other systems with firewalld:
       sudo firewall-cmd --permanent --add-service=dlna-music-renderer
       sudo firewall-cmd --reload

     Ubuntu with ufw turned on:
       sudo ufw allow 49494/tcp
       sudo ufw allow 1900/udp

   That opens TCP 49494 (UPnP and the settings page) and UDP 1900
   (discovery). If you change http_port in renderer.toml, open that port
   instead.

3. Open the settings page in a browser, choose the audio device and name
   the renderer:

     http://<this machine's address>:49494

What a first-time installation does:

- Installs the program as /usr/bin/dlna_music_renderer.

- Creates a system account, dlna-renderer, that the renderer runs as. It is
  not root and cannot log in. It is given access to the sound devices (the
  "audio" group) by the service.

- Installs and enables the system service (daemon) dlna-music-renderer. It
  starts at boot, whether or not anybody logs in, and is restarted if it
  stops.

- Creates the settings file /etc/dlna_music_renderer/renderer.toml. On its
  first run the renderer gives itself a unique identity (UUID) and a
  default name, and saves them there.


Updating to a new version
-------------------------

Do NOT uninstall the old version first. Install the new package over it,
and it is upgraded in place:

  Debian, Ubuntu, Raspberry Pi OS:
    sudo apt install ./dlna-music-renderer_0.5.2-1_arm64.deb

  Fedora, RHEL, Rocky, Alma:
    sudo dnf install ./dlna-music-renderer-0.5.2-1.x86_64.rpm

  openSUSE:
    sudo zypper install ./dlna-music-renderer-0.5.2-1.x86_64.rpm

What an update does:

- Replaces the program with the new version and restarts the renderer
  with it. Anything playing stops; start it again from your control point.

- Keeps /etc/dlna_music_renderer/renderer.toml as it is: the renderer's
  name, identity (UUID), port and audio settings. Control points see the
  same renderer as before, so there is nothing to set up again.

- Leaves the service as you had it: if you had turned off start at boot
  ("systemctl disable"), it stays off.

There is no need to repeat the firewall step or to visit the settings page.

To check the update worked:

  dpkg -s dlna-music-renderer | grep Version     (Debian, Ubuntu, Pi OS)
  rpm -q dlna-music-renderer                     (Fedora, RHEL, openSUSE)
  systemctl status dlna-music-renderer           should say "active (running)"

The settings page also shows the version at the top.

Removing the old version first is not needed, and it costs the settings
on Fedora/RHEL/openSUSE ("dnf remove") and with "apt purge", which gives
the renderer a new identity. Only do that to start again from scratch
(see "Uninstalling").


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

The renderer knows when it runs as this service, and then turns off the
Shutdown button on the settings page: the service would only start it
again. Hover over the button to see the command that stops it,
"sudo systemctl stop dlna-music-renderer". The Restart button still works.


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

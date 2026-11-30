# asteroid-jukebox

A Spotify player for [AsteroidOS](https://asteroidos.org) watches. The watch plays over its own Wi-Fi,
without a phone, and shows up as a Spotify Connect device.

- playlists and liked songs, queue, cover, shuffle and repeat
- one volume: the watch's media level, which Spotify's slider shows and changes too
- control from the watch, or from any Spotify app of your account
- not visible to others in the Wi-Fi, except while you sign in or connect the library
- keeps playing after the app is closed and with the screen off
- English and Polish

## Requirements

- AsteroidOS on a 32-bit ARM watch, with glibc 2.38 or later and working PulseAudio output.
- Wi-Fi on the watch.
- A kernel with iptables, its owner match, and seccomp filters.
- Spotify Premium.
- A personal key for [Spotify Soloist](https://developer.spotify.com/dashboard/soloist).

## Install

Build the packages as described below and install them on the watch:

```sh
opkg install jukeboxd_*.ipk asteroid-jukebox_*.ipk
```

Put the Soloist key into a file and run, on the computer:

```sh
tools/install-soloist.sh root@<watch> <key file>
```

It downloads Soloist from Spotify and copies it to the watch. A build of Soloist works for 90 days;
run the script again, without the key, to get a newer one.

## Sign in

1. Open **Jukebox** on the watch and tap **Signed out**. From now on, for at most five minutes, everybody in
   the Wi-Fi sees the watch and can choose it.
2. In Spotify on a phone in the same Wi-Fi, choose **AsteroidOS** as the device. Keep the watch's screen
   on until it connects.
3. For playlists and liked songs, tap **Connect library** and choose **AsteroidOS Library** the same way.

## How it works

`jukeboxd` runs Soloist, Spotify's own player, and controls it over its local API. The app and MPRIS
clients talk to `jukeboxd` over D-Bus, which starts it on demand. It exits after three minutes without
music or an open app.

Soloist announces the watch to the whole Wi-Fi for as long as it runs, and anybody there could take it over.
`jukebox-guard` therefore starts it in a group of its own, `soloist`, without IPv6, and
`jukebox-rules.service` drops what that group sends to the local network by UDP or multicast and the answers to
connections from outside. If that does not work on a watch, Soloist does not start. Your own Spotify apps
reach it through Spotify. Only signing in runs Soloist without the guard, and connecting the library announces
`jukeboxd`: while the app is shown, and for at most five minutes.

Soloist cannot list a library, so that is read through
[librespot](https://github.com/librespot-org/librespot), an unofficial client. It is used only after
**Connect library**; playing music does not need it.

Soloist's volume is its stream's in PulseAudio, and that is the media level of the watch. `jukeboxd` tells Soloist
when the level is changed on the watch. Where PulseAudio keeps no such level, the volume is Soloist's alone.

While music plays, `jukebox-powerd` keeps the watch from suspending and raises the lowest CPU
frequency, as Soloist stutters with the screen off otherwise.

## Build

Add `layer/` to `bblayers.conf` of an AsteroidOS build and run:

```sh
bitbake asteroid-jukebox
```

The recipes build the last commit on `main`. The packages are in `tmp/deploy/ipk/`.

To run the tests of the daemon, use `cargo test` in `daemon/`.

## Credits

- [librespot](https://github.com/librespot-org/librespot), which reads the library and starts lists from a
  chosen song.
- [Spotifast](https://github.com/crmne/spotifast), whose fork of librespot is used and whose code the library
  reads come from.

## License

GPL-3.0-or-later, see [`LICENSE.md`](LICENSE.md). Not affiliated with Spotify.

# asteroid-jukebox

A Spotify player that runs on an AsteroidOS watch: it plays by itself over
Wi-Fi, or is one more Spotify Connect device. Needs Spotify Premium.

| Directory | What it is |
|---|---|
| `daemon/` | `jukeboxd`, in Rust: runs Spotify Soloist, D-Bus and MPRIS; `jukebox-powerd`, its small root helper |
| `app/` | the QML app, which only talks to the daemon |
| `layer/` | Yocto layer with the recipes of both |
| `tools/` | puts Soloist on a watch |

Music is played by [Spotify Soloist](https://developer.spotify.com/documentation/soloist),
Spotify's own player, through PulseAudio. It is not in this repository, the
packages or the image. Soloist cannot list a library, so playlists and liked
songs are read over a [librespot](https://github.com/librespot-org/librespot)
session, which is not a Spotify product: whether to connect it is the account
owner's decision, and everything else works without it. Parts of the library
code follow [Spotifast](https://github.com/crmne/spotifast) (MIT).

## Setting up

1. Get a Soloist key at https://developer.spotify.com/dashboard/soloist and put
   it into a file readable by you only.
2. `tools/install-soloist.sh root@<watch> <key file>` downloads Spotify's ARM32
   build and puts it into `/opt/soloist`. A build works for 90 days; run it again
   for a newer one.
3. Open the app and, in Spotify on a phone in the same Wi-Fi, choose
   **AsteroidOS**. The screen has to stay on: the Wi-Fi driver drops the search
   for devices when it is off.
4. **Connect library** in the app, and choose **AsteroidOS Library** the same way.

## Power

The daemon is started over D-Bus by the app. With no music and no app open it
leaves after three minutes, sleep included, and Soloist with it. While music plays,
`jukebox-powerd` holds a wake lock and keeps the CPU at 533 MHz or more: with the
display off it would stay near 270 MHz, at which Soloist plays at 39 % of its
pace.

## Building

Add `layer/` to `bblayers.conf` and build `asteroid-jukebox`. The recipes build
the last commit of this repository. After a change of `daemon/Cargo.lock`,
`layer/recipes-jukebox/jukeboxd/jukeboxd-crates.inc` has to be updated.

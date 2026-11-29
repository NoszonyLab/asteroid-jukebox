# asteroid-jukebox

A Spotify player that runs on an AsteroidOS watch: it plays by itself over
Wi-Fi, or is one more Spotify Connect device. Needs Spotify Premium.

| Directory | What it is |
|---|---|
| `daemon/` | `jukeboxd`, in Rust: librespot, PulseAudio, D-Bus and MPRIS |
| `app/` | the QML app, which only talks to the daemon |
| `layer/` | Yocto layer with the recipes of both |

The playback engine (`daemon/src/engine.rs`) comes from
[Spotifast](https://github.com/crmne/spotifast) (MIT), and so does the fork of
librespot it uses. librespot is not a Spotify product: whether to use it with
an account is the account owner's decision.

## Signing in

Open the app, then choose **AsteroidOS** among the devices in Spotify on a phone
in the same Wi-Fi. The watch keeps the sign-in in
`~/.local/state/jukebox/credentials.json`, readable by its user only.

## Battery

The daemon is started over D-Bus by the app. With no music and no app open it
leaves after ten minutes. While music plays it keeps the watch awake through
mce. Covers and up to 256 MB of songs are cached in `~/.cache/jukebox`.

## Building

Add `layer/` to `bblayers.conf` and build `asteroid-jukebox`. The recipes build
the last commit of this repository. After a change of `daemon/Cargo.lock`,
`layer/recipes-jukebox/jukeboxd/jukeboxd-crates.inc` has to be updated
(`bitbake -c update_crates` or from the lock file).

Tests: `cargo test` in `daemon/`; `cargo test -- --ignored` needs PulseAudio.

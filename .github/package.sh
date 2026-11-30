#!/bin/bash
# package.sh <output directory>: the packages, built with the SDK
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=/dev/null
. "$ASTEROID_SDK_ENV"

# From the environment above.
: "${sdk_work:?}"
out=$1
files=layer/recipes-jukebox/jukeboxd/files
version=$(sdk_version layer/recipes-jukebox/jukeboxd/jukeboxd_git.bb)

sdk_cmake app "$sdk_work/app" "$sdk_work/root-app"
sdk_text "$sdk_work/root-app" asteroid-jukebox COPYING
sdk_ipk .github/packages/asteroid-jukebox "$sdk_work/root-app" "$version" "$out"

root=$sdk_work/root-daemon
sdk_cargo --manifest-path daemon/Cargo.toml --target-dir "$sdk_work/cargo"
install -Dm 755 -t "$root/usr/bin" "$sdk_work"/cargo/armv7-unknown-linux-gnueabihf/release/{jukeboxd,jukebox-powerd,jukebox-guard}
install -Dm 644 -t "$root/usr/lib/systemd/user" $files/jukeboxd.service
install -Dm 644 -t "$root/usr/lib/systemd/system" $files/jukebox-powerd.service $files/jukebox-rules.service
install -Dm 644 -t "$root/usr/share/jukebox" $files/jukebox.rules
install -Dm 755 -t "$root/usr/libexec" $files/jukebox-rules
install -Dm 644 -t "$root/usr/share/dbus-1/services" $files/org.asteroidos.Jukebox.service
install -Dm 644 -t "$root/usr/share/dbus-1/system-services" $files/org.asteroidos.JukeboxPower.service
install -Dm 644 -t "$root/usr/share/dbus-1/system.d" $files/org.asteroidos.JukeboxPower.conf
sdk_licenses "$root" jukeboxd daemon/Cargo.toml
sdk_text "$root" jukeboxd COPYING third_party/spotifast/LICENSE third_party/governor/LICENSE.governor
sdk_ipk .github/packages/jukeboxd "$root" "$version" "$out"

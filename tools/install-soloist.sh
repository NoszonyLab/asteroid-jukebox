#!/bin/bash
# install-soloist.sh root@<watch> [<key file>]
# Downloads Spotify's ARM32 build of Soloist and puts it into /opt/soloist on
# the watch. The API key goes over stdin, so it is in no argument list.
# Options for ssh, such as the host key file, go into SSH_OPTS.
set -euo pipefail
watch=${1:?root@<watch>}
key=${2:-}
read -ra opts <<< "${SSH_OPTS:-}"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
curl -fsS --proto '=https' -o "$work/soloist.tar.gz" https://soloist-builds.spotifycdn.com/soloist_release_arm32.tar.gz
tar xzf "$work/soloist.tar.gz" -C "$work" --no-same-owner soloist
sum=$(sha256sum < "$work/soloist")
got=$(ssh "${opts[@]}" "$watch" 'mkdir -p /opt/soloist && cat > /opt/soloist/soloist.new && chmod 755 /opt/soloist/soloist.new && sha256sum < /opt/soloist/soloist.new' < "$work/soloist")
[ "$sum" = "$got" ] || { echo "the copy on the watch differs" >&2; exit 1; }
ssh "${opts[@]}" "$watch" 'su ceres -s /bin/sh -c "/opt/soloist/soloist.new --version" && mv /opt/soloist/soloist.new /opt/soloist/soloist'
if [ -n "$key" ]; then
    ssh "${opts[@]}" "$watch" 'su ceres -s /bin/sh -c "umask 077; export HOME=/home/ceres; mkdir -p ~/.local/share/soloist; /opt/soloist/soloist setup-api-key --data-dir ~/.local/share/soloist"' < "$key"
fi

# License

Copyright (C) 2026 Jakub Mendyka

This repository is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version.

It is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU General Public License for more details.

The full license text is in [`COPYING`](COPYING).

SPDX-License-Identifier: `GPL-3.0-or-later`

## Third-party components

- `daemon/src/reads.rs` and parts of `daemon/src/library.rs` and `daemon/src/soloist.rs` are derived from [Spotifast](https://github.com/crmne/spotifast), Copyright (c) 2026 Carmine Paolino, licensed under the MIT License, whose text is in [`third_party/spotifast/LICENSE`](third_party/spotifast/LICENSE).
- The build files of `app/` follow those of [asteroid-music](https://github.com/AsteroidOS/asteroid-music) by the AsteroidOS project, licensed under the GNU General Public License, version 3 or later.

## Not in this repository

- Spotify Soloist belongs to Spotify and is not covered by the GPL. `tools/install-soloist.sh` downloads it from Spotify; it runs as a separate program and must not be redistributed with the packages.
- The daemon is built with [librespot](https://github.com/librespot-org/librespot) (MIT) and other Rust crates, listed in `daemon/Cargo.lock`, each under its own license. They are fetched at build time. The license texts are in the package, in `/usr/share/licenses/jukeboxd`; that of [governor](https://github.com/boinkor-net/governor), Copyright (c) 2023 Andreas Fuchs, MIT License, which the crate lacks, is in [`third_party/governor/LICENSE.governor`](third_party/governor/LICENSE.governor).

Spotify is a trademark of Spotify AB. This project is not affiliated with, endorsed by or supported by Spotify.

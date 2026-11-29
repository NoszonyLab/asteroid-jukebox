SUMMARY = "Spotify Connect player daemon for AsteroidOS"
HOMEPAGE = "https://github.com/NoszonyLab/asteroid-jukebox"
LICENSE = "GPL-3.0-or-later & MIT"
LIC_FILES_CHKSUM = "file://COPYING;md5=1ebbd3e34237af26da5dc08a4e440464 \
                    file://third_party/spotifast/LICENSE;md5=75e786d61b6260d040dd6d30882fc381"

SRC_URI = "${JUKEBOX_SRC_URI};name=jukebox \
           git://github.com/crmne/librespot.git;protocol=https;nobranch=1;name=librespot;destsuffix=librespot \
           git://github.com/crmne/hyper-proxy2.git;protocol=https;nobranch=1;name=hyperproxy;destsuffix=hyper-proxy2 \
           file://jukeboxd.service \
           file://org.asteroidos.Jukebox.service \
           file://jukebox-powerd.service \
           file://org.asteroidos.JukeboxPower.service \
           file://org.asteroidos.JukeboxPower.conf \
"
SRCREV_jukebox = "${AUTOREV}"
SRCREV_librespot = "46053103d75932e3fa66250d794d4dd827e67c93"
SRCREV_hyperproxy = "efca4811371ddae81c06be168de54194938d70b1"
SRCREV_FORMAT = "jukebox"
PV = "0.2.0+git"
require jukeboxd-crates.inc

inherit cargo

# Soloist, which is Spotify's and not in the package, needs libatomic and plays
# through PulseAudio.
RDEPENDS:${PN} += "ca-certificates libatomic libpulse"

CARGO_SRC_DIR = "daemon"

# The class expects one repository per crate, named after it; librespot is a
# workspace, so do_configure below does this instead.
python cargo_common_do_patch_paths() {
    pass
}

# cargo would fetch the git dependencies itself: they are taken from the
# sources bitbake fetched, and their origin out of the lock file to match.
do_configure:append() {
    sed -i -E \
        -e 's#^librespot-([a-z]+) = \{ git = "[^"]+", rev = "[^"]+"#librespot-\1 = { path = "${UNPACKDIR}/librespot/\1"#' \
        -e 's#^hyper-proxy2 = .*#hyper-proxy2 = { path = "${UNPACKDIR}/hyper-proxy2" }#' \
        ${S}/daemon/Cargo.toml
    sed -i '/^source = "git+/d' ${S}/daemon/Cargo.lock
}

do_install:append() {
    install -Dm 0644 ${UNPACKDIR}/jukeboxd.service ${D}${systemd_user_unitdir}/jukeboxd.service
    install -Dm 0644 ${UNPACKDIR}/org.asteroidos.Jukebox.service \
        ${D}${datadir}/dbus-1/services/org.asteroidos.Jukebox.service
    install -Dm 0644 ${UNPACKDIR}/jukebox-powerd.service ${D}${systemd_system_unitdir}/jukebox-powerd.service
    install -Dm 0644 ${UNPACKDIR}/org.asteroidos.JukeboxPower.service \
        ${D}${datadir}/dbus-1/system-services/org.asteroidos.JukeboxPower.service
    install -Dm 0644 ${UNPACKDIR}/org.asteroidos.JukeboxPower.conf \
        ${D}${datadir}/dbus-1/system.d/org.asteroidos.JukeboxPower.conf
}

FILES:${PN} += "${systemd_user_unitdir} ${systemd_system_unitdir} ${datadir}/dbus-1"

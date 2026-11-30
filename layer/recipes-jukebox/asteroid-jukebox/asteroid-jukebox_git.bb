SUMMARY = "Spotify player for AsteroidOS"
HOMEPAGE = "https://github.com/NoszonyLab/asteroid-jukebox"
LICENSE = "GPL-3.0-or-later"
LIC_FILES_CHKSUM = "file://COPYING;md5=1ebbd3e34237af26da5dc08a4e440464"

SRC_URI = "${JUKEBOX_SRC_URI}"
SRCREV = "${AUTOREV}"
PV = "0.4.0+git"

require recipes-asteroid/asteroid-apps/asteroid-app.inc

OECMAKE_SOURCEPATH = "${S}/app"

RDEPENDS:${PN} += "jukeboxd nemo-qml-plugin-dbus"

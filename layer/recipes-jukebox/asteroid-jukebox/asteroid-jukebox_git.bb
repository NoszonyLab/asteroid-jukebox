SUMMARY = "Spotify player for AsteroidOS"
LICENSE = "MIT"
LIC_FILES_CHKSUM = "file://LICENSE;md5=6e4ae1585b00988243cacaed4b09fc5c"

SRC_URI = "${JUKEBOX_SRC_URI}"
SRCREV = "${AUTOREV}"
PV = "0.2.0+git"

require recipes-asteroid/asteroid-apps/asteroid-app.inc

OECMAKE_SOURCEPATH = "${S}/app"

RDEPENDS:${PN} += "jukeboxd nemo-qml-plugin-dbus"

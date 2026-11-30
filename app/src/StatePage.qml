import QtQuick
import org.asteroid.controls

// Shown until the daemon is online.
Item {
    id: page

    property var service
    property bool pairing: service.login === "pairing"
    property bool canSignIn: service.login === "signedout" || service.login === "offline"
    property int secondsLeft: 0

    onPairingChanged: if (pairing) secondsLeft = service.player.sign_in_s || 0
    Component.onDestruction: if (pairing) service.cancelSignIn()

    Connections {
        target: service

        // With the screen off nobody sees the announcement.
        function onAwakeChanged() {
            if (!service.awake && page.pairing)
                service.cancelSignIn()
        }

        function onPlayerChanged() {
            if (page.pairing)
                page.secondsLeft = service.player.sign_in_s || 0
        }
    }

    Timer {
        interval: 1000
        repeat: true
        running: page.pairing && service.awake
        onTriggered: {
            page.secondsLeft = Math.max(0, page.secondsLeft - 1)
            if (page.secondsLeft % 5 === 0)
                service.keepSignIn()
        }
    }

    function time(seconds) {
        return Math.floor(seconds / 60) + ":" + ("0" + seconds % 60).slice(-2)
    }

    StatusPage {
        anchors.fill: parent
        icon: {
            switch (service.login) {
            case "signedout": return "ios-log-in"
            case "pairing": return "ios-phone-portrait"
            case "offline": return "ios-cloud-outline"
            case "unprotected":
            case "setup":
            case "expired": return "ios-alert-outline"
            default: return "ios-sync"
            }
        }
        text: {
            if (service.login === "signedout") {
                //% "<h3>Signed out</h3>Tap to sign in"
                return qsTrId("id-signed-out") + (service.player.error ? "<br>" + service.player.error : "")
            }
            if (service.login === "pairing") {
                //% "<h3>Visible %2</h3>In Spotify in this Wi-Fi, choose %1. Tap to cancel."
                return qsTrId("id-pair").arg(service.player.device).arg(page.time(page.secondsLeft))
            }
            if (service.login === "offline") {
                //% "<h3>Offline</h3>Hold to sign in again"
                return qsTrId("id-offline")
            }
            if (service.login === "unprotected") {
                //% "<h3>Not started</h3>Soloist cannot start hidden (%1)"
                return qsTrId("id-unprotected").arg(service.player.error || "")
            }
            if (service.login === "setup") {
                //% "<h3>No player</h3>Spotify Soloist is not installed."
                return qsTrId("id-setup")
            }
            if (service.login === "expired") {
                //% "<h3>Update needed</h3>This Spotify Soloist has expired."
                return qsTrId("id-expired")
            }
            //% "Connecting"
            return qsTrId("id-connecting")
        }
    }

    MouseArea {
        anchors.fill: parent
        enabled: page.pairing || page.canSignIn
        onClicked: {
            if (page.pairing)
                service.cancelSignIn()
            else if (service.login === "signedout")
                service.signIn()
        }
        onPressAndHold: if (service.login === "offline") service.signIn()
    }
}

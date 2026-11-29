import QtQuick
import org.asteroid.controls

// Shown until the daemon is online.
Item {
    property var service

    StatusPage {
        icon: {
            switch (service.login) {
            case "pairing": return "ios-phone-portrait"
            case "offline": return "ios-cloud-outline"
            case "setup":
            case "expired": return "ios-alert-outline"
            default: return "ios-sync"
            }
        }
        text: {
            if (service.login === "pairing") {
                //% "<h3>Sign in</h3>In Spotify on a phone in the same Wi-Fi, choose %1 as the device. Keep the screen on."
                return qsTrId("id-pair").arg(service.player.device)
            }
            if (service.login === "offline") {
                //% "<h3>Offline</h3>No connection to Spotify. If it lasts, choose %1 in Spotify again."
                return qsTrId("id-offline").arg(service.player.device)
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
}

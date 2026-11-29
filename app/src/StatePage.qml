import QtQuick
import org.asteroid.controls

// Shown until the daemon is online.
Item {
    property var service

    StatusPage {
        icon: service.login === "pairing" ? "ios-phone-portrait"
                                          : (service.login === "offline" ? "ios-cloud-outline" : "ios-sync")
        text: {
            if (service.login === "pairing") {
                //% "<h3>Sign in</h3>In Spotify on a phone in the same Wi-Fi, choose %1 as the device."
                return qsTrId("id-pair").arg(service.player.device)
            }
            if (service.login === "offline") {
                //% "<h3>Offline</h3>Spotify cannot be reached."
                return qsTrId("id-offline")
            }
            //% "Connecting"
            return qsTrId("id-connecting")
        }
    }
}

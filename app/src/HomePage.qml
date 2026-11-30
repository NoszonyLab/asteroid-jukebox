import QtQuick
import org.asteroid.controls

Item {
    id: page

    property var service
    property var stack
    property var playerComponent
    property var tracksComponent
    property bool failed: false
    property string library: service.player.library || "none"

    onLibraryChanged: {
        if (library === "ready" && playlists.count === 0)
            load()
        else if (library === "none") {
            playlists.clear()
            failed = false
        }
    }
    Component.onCompleted: if (library === "ready" && playlists.count === 0) load()

    function load() {
        failed = false
        service.library(function (json) {
            playlists.clear()
            JSON.parse(json).forEach(function (row) { playlists.append(row) })
        }, function () { failed = true })
    }

    function open(list, title) {
        stack.push(tracksComponent, { "service": service, "list": list, "title": title })
    }

    ListModel { id: playlists }

    ListView {
        anchors.fill: parent
        model: playlists

        header: Column {
            width: page.width

            Item { width: 1; height: Dims.h(20) }

            RowDelegate {
                width: page.width
                height: visible ? Dims.l(20) : 0
                visible: service.player.active === true
                iconName: service.player.playing ? "ios-musical-notes" : "ios-pause"
                title: service.player.title || ""
                subtitle: service.player.artists || ""
                onClicked: stack.push(playerComponent, { "service": service, "stack": stack,
                                                         "tracksComponent": tracksComponent })
            }

            RowDelegate {
                width: page.width
                height: visible ? Dims.l(20) : 0
                visible: page.library === "ready"
                iconName: "ios-heart"
                //% "Liked songs"
                title: qsTrId("id-liked")
                onClicked: page.open("liked", title)
            }

            RowDelegate {
                width: page.width
                height: visible ? Dims.l(20) : 0
                visible: page.library !== "ready"
                iconName: page.library === "pairing" ? "ios-phone-portrait" : "ios-albums-outline"
                //% "Choose in Spotify:"
                title: page.library === "pairing" ? qsTrId("id-choose")
                                                  //% "Connect library"
                                                  : qsTrId("id-connect-library")
                //% "Playlists and liked songs"
                subtitle: page.library === "pairing" ? service.player.library_device
                                                     : qsTrId("id-library-hint")
                onClicked: {
                    if (page.library === "none")
                        service.connectLibrary()
                    else
                        service.cancelLibrary()
                }
            }

            RowDelegate {
                width: page.width
                height: visible ? Dims.l(20) : 0
                visible: page.failed
                iconName: "ios-sync"
                //% "Try again"
                title: qsTrId("id-retry")
                subtitle: service.problem
                onClicked: page.load()
            }
        }

        delegate: RowDelegate {
            iconName: "ios-list"
            title: model.name
            //% "%n song(s)"
            subtitle: qsTrId("id-songs", model.total)
            onClicked: page.open(model.uri, model.name)
        }

        footer: Column {
            width: page.width

            RowDelegate {
                width: page.width
                height: visible ? Dims.l(20) : 0
                visible: page.library === "ready"
                iconName: "ios-log-out"
                //% "Disconnect library"
                title: qsTrId("id-disconnect")
                //% "Hold to disconnect"
                subtitle: qsTrId("id-hold-to-disconnect")
                onHeld: service.forgetLibrary()
            }

            RowDelegate {
                width: page.width
                height: Dims.l(20)
                iconName: "ios-log-in"
                //% "Sign in again"
                title: qsTrId("id-sign-in-again")
                //% "Hold: shows the watch in the Wi-Fi"
                subtitle: qsTrId("id-hold-to-sign-in")
                onHeld: service.signIn()
            }

            Item { width: 1; height: Dims.h(20) }
        }
    }

    PageHeader {
        //% "Jukebox"
        text: qsTrId("id-app-launcher-name")
    }
}

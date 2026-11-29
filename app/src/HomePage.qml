import QtQuick
import org.asteroid.controls

Item {
    id: page

    property var service
    property var stack
    property var playerComponent
    property var tracksComponent
    property bool failed: false
    property bool online: service.login === "online"

    onOnlineChanged: if (online && playlists.count === 0) load()
    Component.onCompleted: if (online) load()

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
                iconName: "ios-heart"
                //% "Liked songs"
                title: qsTrId("id-liked")
                onClicked: page.open("liked", title)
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
                iconName: "ios-log-out"
                //% "Sign out"
                title: qsTrId("id-sign-out")
                //% "Hold to sign out"
                subtitle: qsTrId("id-hold-to-sign-out")
                onHeld: service.logout()
            }

            Item { width: 1; height: Dims.h(20) }
        }
    }

    PageHeader {
        //% "Jukebox"
        text: qsTrId("id-app-launcher-name")
    }
}

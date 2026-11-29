import QtQuick
import org.asteroid.controls
import org.asteroid.utils

Item {
    id: page

    property var service
    property var stack
    property var tracksComponent
    property var pop
    property int depth
    property var player: service.player

    function clock(ms) {
        var seconds = Math.floor(ms / 1000)
        var rest = seconds % 60
        return Math.floor(seconds / 60) + ":" + (rest < 10 ? "0" : "") + rest
    }

    Rectangle {
        anchors.fill: parent
        color: "black"
    }

    Image {
        anchors.fill: parent
        source: player.art || ""
        fillMode: Image.PreserveAspectCrop
        asynchronous: true
        // The watch shows it at this size: no need to keep 640 pixels.
        sourceSize.width: page.width
        opacity: 0.45
    }

    Marquee {
        id: title
        anchors.top: parent.top
        anchors.topMargin: Dims.h(11)
        anchors.horizontalCenter: parent.horizontalCenter
        width: DeviceSpecs.hasRoundScreen ? Dims.w(58) : Dims.w(80)
        height: Dims.h(10)
        font.bold: true
        text: player.title || ""
        paused: !service.awake
    }

    Label {
        id: artists
        anchors.top: title.bottom
        anchors.horizontalCenter: parent.horizontalCenter
        width: Dims.w(70)
        horizontalAlignment: Text.AlignHCenter
        textFormat: Text.PlainText
        font.pixelSize: Dims.l(5)
        opacity: 0.8
        text: player.error ? player.error : (player.artists || "")
    }

    IconButton {
        id: play
        anchors.centerIn: parent
        width: Dims.l(30)
        iconName: player.playing ? "ios-pause" : "ios-play"
        opacity: player.loading ? 0.5 : 1
        onClicked: service.toggle()
    }

    IconButton {
        anchors.left: parent.left
        anchors.leftMargin: Dims.w(8)
        anchors.verticalCenter: parent.verticalCenter
        iconName: "ios-skip-backward"
        width: Dims.l(17)
        onClicked: service.previous()
    }

    IconButton {
        anchors.right: parent.right
        anchors.rightMargin: Dims.w(8)
        anchors.verticalCenter: parent.verticalCenter
        iconName: "ios-skip-forward"
        width: Dims.l(17)
        onClicked: service.next()
    }

    Rectangle {
        id: track
        anchors.horizontalCenter: parent.horizontalCenter
        y: Dims.h(69)
        width: Dims.w(56)
        height: Dims.h(1.4)
        radius: height / 2
        color: "#55ffffff"

        Rectangle {
            width: player.duration_ms > 0
                   ? parent.width * Math.min(1, service.position / player.duration_ms) : 0
            height: parent.height
            radius: parent.radius
            color: "white"
        }
    }

    Label {
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: track.top
        font.pixelSize: Dims.l(4.5)
        opacity: 0.8
        text: page.clock(service.position) + " / " + page.clock(player.duration_ms || 0)
    }

    Row {
        anchors.horizontalCenter: parent.horizontalCenter
        y: Dims.h(72)
        spacing: Dims.w(2)

        IconButton {
            width: Dims.l(13)
            iconName: "ios-volume-down"
            onClicked: service.setVolume(player.volume - 5)
        }
        IconButton {
            width: Dims.l(13)
            iconName: "ios-shuffle"
            opacity: player.shuffle ? 1 : 0.4
            onClicked: service.toggleShuffle()
        }
        IconButton {
            width: Dims.l(13)
            iconName: "ios-repeat"
            opacity: player.repeat !== "off" ? 1 : 0.4
            onClicked: service.nextRepeat()

            Label {
                anchors.right: parent.right
                anchors.bottom: parent.bottom
                visible: player.repeat === "track"
                text: "1"
                font.pixelSize: Dims.l(4)
            }
        }
        IconButton {
            width: Dims.l(13)
            iconName: "ios-volume-up"
            onClicked: service.setVolume(player.volume + 5)
        }
    }

    IconButton {
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottom: parent.bottom
        anchors.bottomMargin: Dims.h(2)
        width: Dims.l(12)
        iconName: "ios-list"
        onClicked: stack.push(tracksComponent, {
            "service": service,
            "list": "queue",
            //% "Up next"
            "title": qsTrId("id-up-next")
        })
    }
}

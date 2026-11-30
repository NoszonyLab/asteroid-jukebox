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
    // Shown while it changes, and ahead of what the daemon says.
    property int volume: player.volume || 0
    property int step: 0

    function changeVolume() {
        // To the next ten, as the other sliders of the watch.
        var tens = step > 0 ? Math.floor(volume / 10) + 1 : Math.ceil(volume / 10) - 1
        var wanted = Math.max(0, Math.min(100, tens * 10))
        shown.restart()
        if (wanted === volume)
            return
        volume = wanted
        service.setVolume(volume)
    }

    Timer {
        id: shown
        interval: 1500
        // From here on the daemon's word counts again.
        onTriggered: page.volume = Qt.binding(function () { return page.player.volume || 0 })
    }

    Timer {
        interval: 200
        repeat: true
        running: (down.repeating && down.containsPress) || (up.repeating && up.containsPress)
        onTriggered: page.changeVolume()
    }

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
        text: shown.running ? page.volume + "%"
                            : page.clock(service.position) + " / " + page.clock(player.duration_ms || 0)
    }

    Row {
        anchors.horizontalCenter: parent.horizontalCenter
        y: Dims.h(72)
        spacing: Dims.w(2)

        IconButton {
            width: Dims.l(13)
            id: down
            property bool repeating: false
            iconName: "ios-volume-down"
            onPressed: page.step = -1
            onClicked: page.changeVolume()
            onPressAndHold: repeating = true
            onReleased: repeating = false
            onCanceled: repeating = false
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
            id: up
            property bool repeating: false
            iconName: "ios-volume-up"
            onPressed: page.step = 1
            onClicked: page.changeVolume()
            onPressAndHold: repeating = true
            onReleased: repeating = false
            onCanceled: repeating = false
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

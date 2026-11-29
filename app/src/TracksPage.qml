import QtQuick
import org.asteroid.controls

// A list of songs: a playlist, the liked ones, or what plays next.
Item {
    id: page

    property var service
    property string list
    property string title
    property var pop
    property int depth
    property bool isQueue: list === "queue"
    property int total: -1
    property bool busy: false
    property bool failed: false
    property string queued: ""

    Component.onCompleted: more()

    function more() {
        if (busy || (total >= 0 && (isQueue || rows.count >= total)))
            return
        busy = true
        failed = false
        if (isQueue) {
            service.queue(function (json) { page.take(JSON.parse(json)) }, page.fail)
        } else {
            service.tracks(list, rows.count, function (json) {
                var answer = JSON.parse(json)
                page.take(answer.items)
                // An empty page ends the list, whatever its total says.
                page.total = answer.items.length > 0 ? answer.total : rows.count
            }, page.fail)
        }
    }

    function take(items) {
        items.forEach(function (row) { rows.append(row) })
        total = rows.count
        busy = false
    }

    function fail() {
        busy = false
        failed = true
    }

    ListModel { id: rows }

    ListView {
        id: view
        anchors.fill: parent
        model: rows
        onAtYEndChanged: if (atYEnd && rows.count > 0 && !page.failed) page.more()

        header: Item { width: 1; height: Dims.h(20) }

        delegate: RowDelegate {
            title: model.title
            //% "Added to the queue"
            subtitle: page.queued === model.uri ? qsTrId("id-queued") : model.artists
            current: service.player.uri === model.uri
            onClicked: if (!page.isQueue) service.play(page.list, model.uri, model.index)
            onHeld: {
                if (page.isQueue)
                    return
                var uri = model.uri
                service.addToQueue(uri, function () {
                    page.queued = uri
                    forget.restart()
                })
            }
        }

        footer: Column {
            width: page.width

            RowDelegate {
                width: page.width
                height: visible ? Dims.l(20) : 0
                visible: page.failed
                iconName: "ios-sync"
                title: qsTrId("id-retry")
                subtitle: service.problem
                onClicked: page.more()
            }

            Item { width: 1; height: Dims.h(20) }
        }
    }

    Timer {
        id: forget
        interval: 2000
        onTriggered: page.queued = ""
    }

    Label {
        anchors.centerIn: parent
        visible: rows.count === 0 && !page.failed
        opacity: 0.7
        text: page.busy
              //% "Loading"
              ? qsTrId("id-loading")
              //% "Nothing here"
              : qsTrId("id-empty")
    }

    PageHeader { text: page.title }
}

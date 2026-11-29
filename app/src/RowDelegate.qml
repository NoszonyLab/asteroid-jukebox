import QtQuick
import org.asteroid.controls
import org.asteroid.utils

// A row of a list: a title and, smaller, what it belongs to.
Item {
    id: row

    property string title
    property string subtitle
    property string iconName
    property bool current: false
    signal clicked()
    signal held()

    width: ListView.view ? ListView.view.width : Dims.w(100)
    height: Dims.l(20)

    HighlightBar {
        id: bar
        forceOn: row.current
        onClicked: row.clicked()
        onPressAndHold: row.held()
    }

    Icon {
        id: icon
        visible: row.iconName !== ""
        name: row.iconName
        width: Dims.l(10)
        height: width
        anchors {
            left: parent.left
            leftMargin: DeviceSpecs.hasRoundScreen ? Dims.w(13) : Dims.w(5)
            verticalCenter: parent.verticalCenter
        }
    }

    Column {
        anchors {
            left: icon.visible ? icon.right : parent.left
            leftMargin: icon.visible ? Dims.w(4)
                                     : (DeviceSpecs.hasRoundScreen ? Dims.w(13) : Dims.w(5))
            right: parent.right
            rightMargin: DeviceSpecs.hasRoundScreen ? Dims.w(13) : Dims.w(5)
            verticalCenter: parent.verticalCenter
        }

        Label {
            width: parent.width
            text: row.title
            textFormat: Text.PlainText
            font.pixelSize: Dims.l(6.5)
        }

        Label {
            width: parent.width
            visible: text !== ""
            text: row.subtitle
            textFormat: Text.PlainText
            font.pixelSize: Dims.l(4.8)
            opacity: 0.7
        }
    }
}

import QtQuick
import Nemo.DBus 2.0

// The daemon, as the pages see it.
Item {
    id: service

    property var player: ({ login: "connecting" })
    property string login: player.login
    property real position: 0
    // What the last call failed with, until the next one succeeds.
    property string problem: ""
    property bool awake: Qt.application.active

    onAwakeChanged: {
        if (awake)
            refresh()
        else if (player.library === "pairing")
            cancelLibrary()
    }

    function refresh() {
        call("GetState", [], apply)
    }

    function apply(json) {
        var state = JSON.parse(json)
        position = state.position_ms
        player = state
    }

    // Answers are JSON; `done` gets the text.
    function call(method, args, done, failed) {
        bus.typedCall(method, args, function (answer) {
            problem = ""
            if (done)
                done(answer)
        }, function (error, message) {
            console.warn("jukebox:", method, message || error)
            problem = message || error
            if (failed)
                failed(problem)
        })
    }

    function play(list, track, index) {
        call("Play", [
            { "type": "s", "value": list },
            { "type": "s", "value": track },
            { "type": "i", "value": index }
        ])
    }

    function toggle() { call("Toggle", []) }
    function next() { call("Next", []) }
    function previous() { call("Previous", []) }
    function toggleShuffle() { call("ToggleShuffle", []) }
    function nextRepeat() { call("NextRepeat", []) }
    function signIn() { call("SignIn", [], refresh) }
    function keepSignIn() { call("KeepSignIn", []) }
    function cancelSignIn() { call("CancelSignIn", [], refresh) }
    function cancelLibrary() { call("CancelLibrary", [], refresh) }
    function connectLibrary() { call("ConnectLibrary", [], refresh) }
    function forgetLibrary() { call("ForgetLibrary", [], refresh) }

    function addToQueue(uri, done) {
        call("AddToQueue", [{ "type": "s", "value": uri }], done)
    }

    function setVolume(percent) {
        call("SetVolume", [{ "type": "u", "value": Math.max(0, Math.min(100, percent)) }])
    }

    function library(done, failed) { call("Library", [], done, failed) }
    function queue(done, failed) { call("Queue", [], done, failed) }

    function tracks(list, offset, done, failed) {
        call("Tracks", [
            { "type": "s", "value": list },
            { "type": "u", "value": offset },
            { "type": "u", "value": 50 }
        ], done, failed)
    }

    DBusInterface {
        id: bus
        bus: DBus.SessionBus
        service: "org.asteroidos.Jukebox"
        path: "/org/asteroidos/Jukebox"
        iface: "org.asteroidos.Jukebox1"
        signalsEnabled: true

        // Typed, or the plugin does not find it.
        function stateChanged(state: string) {
            service.apply(state)
        }
    }

    // The daemon leaves when nobody asks for it, and a lost signal is made up.
    Timer {
        interval: 30000
        repeat: true
        running: service.awake
        onTriggered: service.refresh()
    }

    Timer {
        interval: 1000
        repeat: true
        running: service.awake && player.playing === true && player.loading !== true
        onTriggered: service.position = Math.min(service.position + 1000, player.duration_ms)
    }

    Timer {
        interval: 5000
        repeat: true
        running: service.awake && player.library === "pairing"
        onTriggered: service.call("KeepLibrary", [])
    }

    Component.onCompleted: refresh()
}

import QtQuick
import org.asteroid.controls

Application {
    id: app

    centerColor: "#7A3E9D"
    outerColor: "#12051C"

    Service { id: jukebox }

    Component { id: playerPage; PlayerPage {} }
    Component { id: tracksPage; TracksPage {} }

    Component {
        id: homePage
        HomePage {
            service: jukebox
            stack: layers
            playerComponent: playerPage
            tracksComponent: tracksPage
        }
    }

    Component {
        id: statePage
        StatePage { service: jukebox }
    }

    // A connection that comes and goes must not throw away the open pages:
    // only a sign-out does.
    property bool seenOnline: false
    property string login: jukebox.login
    onLoginChanged: {
        if (login === "online")
            seenOnline = true
        else if (login === "pairing" || login === "signedout" || login === "unprotected")
            seenOnline = false
    }

    LayerStack {
        id: layers
        win: app
        firstPage: app.seenOnline ? homePage : statePage
    }
}

import QtQuick
import QtMultimedia
import org.kde.plasma.plasmoid

WallpaperItem {
    id: root

    property string apiUrl: "http://127.0.0.1:47831/api/v1/status"
    property string activeVideoPath: ""
    property bool shouldPause: false
    property bool shouldUnload: false
    property string fitMode: "fill"
    property double trimStartMs: 0
    property double trimEndMs: 0
    property double savedPositionMs: 0
    property bool controllerReachable: false

    Rectangle {
        anchors.fill: parent
        color: "#000000"
    }

    // Preserves the last visible frame while unloaded so the desktop never flashes black.
    ShaderEffectSource {
        id: frozenStill
        anchors.fill: parent
        sourceItem: videoOutput
        live: false
        hideSource: false
        visible: root.shouldUnload && root.activeVideoPath !== ""
    }

    AudioOutput {
        id: silentAudio
        muted: true
        volume: 0.0
    }

    MediaPlayer {
        id: player
        audioOutput: silentAudio
        loops: root.trimEndMs > root.trimStartMs + 100 ? 1 : MediaPlayer.Infinite
        source: (!root.shouldUnload && root.activeVideoPath !== "")
            ? ("file://" + root.activeVideoPath)
            : ""

        onPositionChanged: function(pos) {
            if (!root.shouldPause && !root.shouldUnload) {
                root.savedPositionMs = pos
            }
            if (root.trimEndMs > root.trimStartMs + 100 && pos >= root.trimEndMs) {
                player.position = root.trimStartMs
                if (!root.shouldPause) {
                    player.play()
                }
            }
        }

        onMediaStatusChanged: function(status) {
            if (status === MediaPlayer.LoadedMedia || status === MediaPlayer.BufferedMedia) {
                var target = Math.max(root.savedPositionMs, root.trimStartMs)
                if (target > 50) {
                    player.position = target
                }
                if (!root.shouldPause && !root.shouldUnload) {
                    player.play()
                } else {
                    player.pause()
                }
            }
        }
    }

    VideoOutput {
        id: videoOutput
        anchors.fill: parent
        visible: !root.shouldUnload
        fillMode: root.fitMode === "fit"
            ? VideoOutput.PreserveAspectFit
            : VideoOutput.PreserveAspectCrop
    }

    Binding {
        target: player
        property: "videoOutput"
        value: videoOutput
    }

    onShouldPauseChanged: {
        if (shouldPause) {
            if (player.playbackState === MediaPlayer.PlayingState) {
                root.savedPositionMs = player.position
                frozenStill.scheduleUpdate()
            }
            player.pause()
        } else if (!shouldUnload && activeVideoPath !== "") {
            player.play()
        }
    }

    onShouldUnloadChanged: {
        if (shouldUnload) {
            if (player.playbackState !== MediaPlayer.StoppedState) {
                root.savedPositionMs = player.position
                frozenStill.scheduleUpdate()
            }
            player.stop()
        } else if (activeVideoPath !== "" && !shouldPause) {
            player.play()
        }
    }

    // Gentle loopback status sync with local Driftframe controller (control-only, never streams video).
    Timer {
        interval: 500
        running: true
        repeat: true
        triggeredOnStart: true
        onTriggered: {
            var xhr = new XMLHttpRequest()
            xhr.open("GET", root.apiUrl)
            xhr.onreadystatechange = function() {
                if (xhr.readyState !== XMLHttpRequest.DONE) return
                if (xhr.status !== 200) {
                    if (root.controllerReachable) {
                        root.controllerReachable = false
                        root.shouldPause = true
                        root.shouldUnload = true
                    }
                    return
                }
                root.controllerReachable = true
                try {
                    var st = JSON.parse(xhr.responseText)
                    var vp = (st.config && st.config.video_path) ? st.config.video_path : ""
                    if (vp !== root.activeVideoPath) {
                        root.savedPositionMs = 0
                        root.activeVideoPath = vp
                    }
                    root.fitMode = (st.config && st.config.fit_mode) ? st.config.fit_mode : "fill"
                    root.trimStartMs = (st.config && st.config.trim_start_sec) ? st.config.trim_start_sec * 1000 : 0
                    root.trimEndMs = (st.config && st.config.trim_end_sec) ? st.config.trim_end_sec * 1000 : 0
                    root.shouldPause = !!(st.playback && st.playback.paused)
                    root.shouldUnload = !!(st.playback && st.playback.unloaded)
                } catch (e) {
                }
            }
            xhr.send()
        }
    }

    Component.onDestruction: {
        player.stop()
    }
}

package com.befeast.okplayer.tv

import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/** What the player does now: `okp_core::remote::HostState`. `item` stays here, the server
 * turns it into a title and a picture link. */
data class HostState(
    val status: Status = Status.IDLE,
    val title: String? = null,
    val item: String? = null,
    val position: Double = 0.0,
    val duration: Double? = null,
    val message: String? = null,
) {
    enum class Status { IDLE, OPENING, PLAYING, PAUSED, ERROR }

    /** `source` changes with every video that opens or closes. */
    fun json(source: Long, failedPlay: FailedPlay?): String = JSONObject()
        .put("status", status.name.lowercase())
        .put("title", title)
        .put("item", item)
        .put("source", source)
        .put("position", position)
        .put("duration", duration)
        // The TV and its own remote keep the volume.
        .put("volume", 100)
        .put("muted", false)
        .put("fullscreen", false)
        .put("can_seek", duration != null)
        .put("can_next", false)
        .put("can_previous", false)
        .put("message", message)
        .put("failed_play", failedPlay?.let { JSONObject().put("id", it.id).put("message", it.message) })
        .toString()
}

/** A choice of a phone that failed before anything was opened. */
data class FailedPlay(val id: String, val message: String)

sealed interface PhoneCommand {
    data object Play : PhoneCommand
    data object Pause : PhoneCommand
    data object Toggle : PhoneCommand
    data object Stop : PhoneCommand
    /** Seconds from the start. */
    data class Seek(val seconds: Double) : PhoneCommand
    /** Seconds, negative goes back. */
    data class Skip(val seconds: Double) : PhoneCommand
    /** Volume, mute, fullscreen, next and previous: a TV has none of them here. */
    data object Unsupported : PhoneCommand
}

sealed interface PhoneEvent {
    data class Command(val command: PhoneCommand) : PhoneEvent
    /** `item` is null for a source this player lacks. */
    data class Play(val id: String, val item: String?, val start: Double) : PhoneEvent
    data class ShowPairing(val pairing: Pairing) : PhoneEvent
    data class HidePairing(val id: String) : PhoneEvent

    companion object {
        /** The drained list, in order. An entry this app does not know is skipped. */
        fun parse(text: String): List<PhoneEvent> = try {
            JSONArray(text).objects().mapNotNull(::event)
        } catch (_: JSONException) {
            emptyList()
        }

        private fun event(json: JSONObject): PhoneEvent? = try {
            json.optJSONObject("command")?.let { Command(command(it)) }
                ?: json.optJSONObject("play")?.let(::play)
                ?: json.optJSONObject("show_pairing")?.let {
                    ShowPairing(
                        Pairing(
                            it.getString("pairing_id"), it.getString("client_name"),
                            it.getString("code"), it.getInt("expires_in"),
                        ),
                    )
                }
                ?: json.optJSONObject("hide_pairing")?.let { HidePairing(it.getString("pairing_id")) }
        } catch (_: JSONException) {
            null
        }

        private fun command(json: JSONObject): PhoneCommand = when (json.getString("action")) {
            "play" -> PhoneCommand.Play
            "pause" -> PhoneCommand.Pause
            "toggle" -> PhoneCommand.Toggle
            "stop" -> PhoneCommand.Stop
            "seek" -> PhoneCommand.Seek(json.getDouble("value"))
            "skip" -> PhoneCommand.Skip(json.getDouble("value"))
            else -> PhoneCommand.Unsupported
        }

        private fun play(json: JSONObject): Play {
            val media = json.getJSONObject("media")
            val item = if (media.getString("source") == "jellyfin") media.getString("item") else null
            return Play(
                json.getString("id"), item,
                if (json.getBoolean("resume")) media.optDouble("position", 0.0) else 0.0,
            )
        }
    }
}

data class Pairing(val id: String, val client: String, val code: String, val expiresIn: Int)

data class Phone(val id: String, val name: String)

/** What a phone sees. The core finds the picture by the item. */
fun Session.hostState(): HostState {
    val shown = presentation ?: return HostState()
    val state = HostState(title = shown.item.title, item = shown.item.video?.id)
    val transport = transport
    return when {
        phase == Phase.FAILED -> state.copy(status = HostState.Status.ERROR, message = refusal ?: failure?.message)
        phase == Phase.AWAY -> state.copy(
            status = HostState.Status.PAUSED, position = shown.start, duration = shown.duration,
        )
        transport == null || phase == Phase.LOADING -> state.copy(status = HostState.Status.OPENING)
        // A wait for more data later on is still playing.
        else -> state.copy(
            status = if (transport.paused) HostState.Status.PAUSED else HostState.Status.PLAYING,
            position = transport.position, duration = transport.duration,
        )
    }
}

/** Whether the player took the command. */
fun Session.run(command: PhoneCommand): Boolean {
    val shown = presentation ?: return false
    if (command == PhoneCommand.Stop) {
        closeVideo(shown)
        return true
    }
    if (phase == Phase.AWAY) {
        val to = when (command) {
            PhoneCommand.Pause -> {
                shown.paused = true
                return true
            }
            is PhoneCommand.Seek -> command.seconds
            is PhoneCommand.Skip -> shown.start + command.seconds
            // To play, the app has to come to the front first.
            else -> return false
        }
        val duration = shown.duration
        if (duration == null || !to.isFinite()) return false
        shown.start = to.coerceIn(0.0, duration)
        return true
    }
    val transport = transport
    if (transport == null) {
        // It opens. The player that comes reads this.
        if (phase != Phase.LOADING) return false
        shown.paused = when (command) {
            PhoneCommand.Play -> false
            PhoneCommand.Pause -> true
            PhoneCommand.Toggle -> !shown.paused
            else -> return false
        }
        playbackChanged()
        return true
    }
    fun seek(seconds: Double): Boolean {
        val duration = transport.duration
        if (duration == null || !seconds.isFinite()) return false
        transport.seek(seconds.coerceIn(0.0, duration))
        return true
    }
    when (command) {
        PhoneCommand.Play -> transport.pause(false)
        PhoneCommand.Pause -> transport.pause(true)
        PhoneCommand.Toggle -> transport.pause(!transport.paused)
        is PhoneCommand.Seek -> return seek(command.seconds)
        is PhoneCommand.Skip -> return seek(transport.position + command.seconds)
        PhoneCommand.Stop, PhoneCommand.Unsupported -> return false
    }
    return true
}

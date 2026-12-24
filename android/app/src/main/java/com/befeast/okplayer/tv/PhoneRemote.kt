package com.befeast.okplayer.tv

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/** The shared server behind `okp_remote_*`. */
interface RemoteServer {
    /** The listener, as the core reports it. */
    data class Service(val port: Int, val addresses: List<String>, val type: String, val txt: Map<String, String>)

    /** Null when it listens, or one sentence for the user. */
    fun start(): String?
    fun stop()
    /** Null while nothing listens. */
    fun service(): Service?
    fun publish(state: String)
    fun setPresence(name: String, addresses: List<String>)
    fun cancelPairing(id: String)
    fun phones(): List<Phone>
    /** Null when it is done, or one sentence for the user. */
    fun removePhone(id: String): String?
    fun drain(): List<PhoneEvent>
}

/** Tells phones on this network where the server is. */
interface Announcer {
    fun announce(name: String, service: RemoteServer.Service, onName: (String?) -> Unit)
    fun withdraw()
}

/** The switch survives the app. It is off until the user turns it on. */
interface SwitchStore {
    var enabled: Boolean
}

/** The app's place on the TV's screen. */
interface Stage {
    /** The app's window is on the screen. */
    val visible: Boolean
    /** Android lets the app come to the front by itself. */
    val canOpen: Boolean
    fun open()
    /** The service that keeps the server alive while the app is closed. */
    fun startService()
    fun stopService()
}

/** Runs the shared server while its service lives, carries what phones ask to the session,
 * brings the app to the front for it and shows the pairing code. Used from the main thread. */
class PhoneRemote(
    private val session: Session,
    private val server: RemoteServer,
    private val announcer: Announcer,
    private val switch: SwitchStore,
    private val stage: Stage,
    private val scope: CoroutineScope,
    private val name: () -> String,
    private val addresses: () -> List<String>,
) {
    var enabled by mutableStateOf(switch.enabled); private set
    var pairing by mutableStateOf<Pairing?>(null); private set
    var phones by mutableStateOf(emptyList<Phone>()); private set
    var problem by mutableStateOf<String?>(null); private set
    var service by mutableStateOf<RemoteServer.Service?>(null); private set
    /** The name phones find the player under, once it is announced. */
    var announcedAs by mutableStateOf<String?>(null); private set

    private var serving = false
    private var loop: Job? = null
    private var expiry: Job? = null
    private var presence: Pair<String, List<String>>? = null
    /** The play a phone waits for. Another play or a stop replaces it. */
    private var wantedPlay: String? = null
        set(id) {
            field = id
            // Whatever comes next, a film left behind no longer starts by itself.
            if (session.phase == Phase.AWAY) session.presentation?.paused = true
            refused = false
        }
    /** Plays a phone asked for that are not settled. The film left behind waits for them. */
    private var choices = 0
    private var returns = 0
    /** Shown to phones for a while: the film left behind may not come back by itself. */
    private var refused = false
    private var failedPlay: FailedPlay? = null

    init {
        phones = server.phones()
        session.onPlaybackChange = ::publish
    }

    fun setOn(on: Boolean) {
        switch.enabled = on
        enabled = on
        // A service that is still starting sees the switch and ends by itself. Android would
        // punish the app for stopping it earlier.
        if (on) stage.startService() else if (serving) stage.stopService()
        reconcile()
    }

    /** After a boot, an update or a forced stop. */
    fun resume() {
        if (enabled) stage.startService()
    }

    /** The service began or ended. Nothing listens without it. */
    fun setServing(on: Boolean) {
        serving = on
        reconcile()
    }

    fun remove(phone: Phone) {
        problem = server.removePhone(phone.id)
        phones = server.phones()
    }

    private fun reconcile() {
        if (!enabled || !serving) return stop()
        if (loop != null) return
        loop = scope.launch {
            var lookedAt = 0
            while (isActive) {
                // Right after a boot the network can come later than this.
                if (lookedAt++ % RECONNECT_SECONDS == 0 && session.disconnected) launch { session.retry() }
                if (service == null) start()
                if (service == null) {
                    delay(RETRY_MS)
                    continue
                }
                delay(1_000)
                refreshPresence()
                publish()
                phones = server.phones()
            }
        }
    }

    private fun start() {
        // The first request must not be answered from an old picture.
        refreshPresence()
        server.publish(state())
        problem = server.start()
        if (problem != null) return
        service = server.service()
        announce()
    }

    private fun stop() {
        loop?.cancel()
        loop = null
        hidePairing()
        wantedPlay = null
        failedPlay = null
        presence = null
        problem = null
        if (service == null) return
        service = null
        announcer.withdraw()
        announcedAs = null
        server.stop()
    }

    private fun announce() {
        val service = service ?: return
        announcer.withdraw()
        announcedAs = null
        announcer.announce(name(), service) { if (this.service != null) announcedAs = it }
    }

    /** The server refuses a connection on an address that is not listed. */
    private fun refreshPresence() {
        val next = name() to addresses()
        val previous = presence
        if (next == previous) return
        presence = next
        server.setPresence(next.first, next.second)
        if (service == null) return
        service = server.service()
        if (previous?.first != next.first) announce()
    }

    private fun state(): String {
        val state = session.hostState()
        // The core passes a sentence on only with an error.
        val told = if (refused && session.phase == Phase.AWAY) {
            state.copy(status = HostState.Status.ERROR, message = CLOSED)
        } else state
        return told.json(session.opens, failedPlay)
    }

    private fun publish() {
        if (service != null) server.publish(state())
    }

    /** The core has events. */
    fun drain() = server.drain().forEach(::handle)

    private fun handle(event: PhoneEvent) {
        if (service == null) return
        when (event) {
            is PhoneEvent.Command -> {
                val command = event.command
                refused = false
                if (command == PhoneCommand.Stop) wantedPlay = null
                if (!session.run(command) && (command == PhoneCommand.Play || command == PhoneCommand.Toggle)) {
                    playLeftBehind(command)
                }
                // The server waits a moment for the new state before it answers.
                publish()
            }
            is PhoneEvent.Play -> play(event)
            is PhoneEvent.ShowPairing -> showPairing(event.pairing)
            is PhoneEvent.HidePairing -> {
                if (pairing?.id == event.id) hidePairing()
                phones = server.phones()
            }
        }
    }

    private fun play(request: PhoneEvent.Play) {
        wantedPlay = request.id
        if (request.item == null) return failed(request.id, "This TV cannot play that.")
        choices += 1
        scope.launch {
            val wanted = { service != null && wantedPlay == request.id }
            var problem = if (!appear(wanted)) CLOSED else {
                // Somebody can press Home while the server is asked.
                session.playChosen(request.item, request.start) { wanted() && stage.visible }
            }
            if (problem == Session.REPLACED && !stage.visible) problem = LEFT
            problem?.let { failed(request.id, it) }
            choices -= 1
            if (stage.visible) appeared()
        }
    }

    /** The app is on the screen. What a phone chose replaces the film left behind. */
    fun appeared() {
        if (choices == 0) session.comeBack()
    }

    /** Brings the app back with the film that was playing when it left the screen. */
    private fun playLeftBehind(command: PhoneCommand) {
        val film = session.presentation ?: return
        // The film a phone chose a moment ago opens and plays, not this one.
        if (session.phase != Phase.AWAY || choices > 0) return
        val coming = !film.paused
        if (coming && command == PhoneCommand.Play) return
        val mine = "return ${++returns}"
        wantedPlay = mine
        if (coming) return
        film.paused = false
        scope.launch {
            val came = appear { service != null && wantedPlay == mine && !film.paused }
            if (wantedPlay != mine) return@launch
            wantedPlay = null
            if (came || session.phase != Phase.AWAY) return@launch
            refused = true
            publish()
            delay(TOLD_MS)
            if (mine != "return $returns") return@launch
            refused = false
            publish()
        }
    }

    /** False when the app cannot come to the front. A film never plays without a picture. */
    private suspend fun appear(wanted: () -> Boolean): Boolean {
        if (stage.visible) return true
        if (!stage.canOpen) return false
        stage.open()
        var waited = 0L
        while (!stage.visible && wanted() && waited < APPEAR_MS) {
            delay(100)
            waited += 100
        }
        return stage.visible || !wanted()
    }

    private fun failed(id: String, message: String) {
        if (wantedPlay != id) return
        wantedPlay = null
        failedPlay = FailedPlay(id, message)
        publish()
    }

    private fun showPairing(next: Pairing) {
        hidePairing()
        pairing = next
        if (!stage.visible) {
            // Nobody could read the code. The phone hears at once that it is over.
            if (!stage.canOpen) return cancelPairing()
            stage.open()
        }
        expiry = scope.launch {
            delay(next.expiresIn * 1_000L)
            cancelPairing()
        }
    }

    fun cancelPairing() {
        val id = pairing?.id ?: return
        hidePairing()
        server.cancelPairing(id)
    }

    private fun hidePairing() {
        pairing = null
        expiry?.cancel()
        expiry = null
    }

    companion object {
        const val RETRY_MS = 15_000L
        const val RECONNECT_SECONDS = 15
        const val APPEAR_MS = 10_000L
        const val TOLD_MS = 10_000L
        const val CLOSED = "OK Player is closed on the TV and may not open by itself. Open it there first."
        const val LEFT = "Somebody left OK Player on the TV before the video opened. Choose it again."
    }
}

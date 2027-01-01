package com.befeast.okplayer.tv

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject

/** The playback clock and controls of the video on screen, without Media3. */
interface Transport {
    /** Where playback is, or is going while it seeks. */
    val position: Double
    val duration: Double?
    val paused: Boolean
    fun pause(on: Boolean)
    fun seek(seconds: Double)
}

/** One opened video. Two openings of the same film are two presentations. */
class Presentation(val item: Item, start: Double) {
    /** Where its stream opens, and opens again after a failure. */
    var start = start; internal set
    /** The film's own picture, which this TV may still fail to play. */
    var copied = false; internal set
    /** A copy has failed. The server encodes it instead. */
    var safe = false; internal set
    /** Its stream opens paused. */
    var paused = false; internal set
    /** It has been on the screen, so its place is worth keeping. */
    var seen = false; internal set
    /** While it has no player nobody else knows it. */
    var duration: Double? = null; internal set
    /** Opens after the app was away. The network of a TV that has just woken can come later. */
    var returning = false; internal set
}

/** `AWAY`: the app left the screen. The film keeps its place and has no player and no stream. */
enum class Phase { LOADING, SHOWING, FAILED, AWAY }

/** The sentence on the TV and on the phone. Never a server's own text. */
enum class Failure(val message: String) {
    OPEN("Jellyfin could not open this video. Check the connection and try again."),
    STREAM("The video stream could not be played."),
    TIMEOUT("The video took too long to load."),
}

/** Presentation state only, after the Apple TV's `TVSession`. The core owns network access,
 * library policy, sign-in and the checks of every reply. Used from the main thread. */
class Session(
    private val store: GrantStore,
    private val scope: CoroutineScope,
    /** What this TV plays, for the core's choice of a stream. */
    private val formats: suspend () -> JSONObject,
    private val send: suspend (JSONObject) -> Reply,
) {
    private var epoch by mutableStateOf(0)
    private var started = false
    var user by mutableStateOf<String?>(null); private set
    var code by mutableStateOf<String?>(null); private set
    var status by mutableStateOf<String?>(null); private set
    var folderStatus by mutableStateOf<String?>(null); private set
    var error by mutableStateOf<String?>(null); private set
    var warning by mutableStateOf<String?>(null); private set
    var saved by mutableStateOf(false); private set
    var libraries by mutableStateOf(emptyList<Item>()); private set
    var path by mutableStateOf(emptyList<Item>()); private set
    var entries by mutableStateOf(emptyList<Item>()); private set
    var nextOffset by mutableStateOf<Int?>(null); private set
    var focusedRow: String? = null
    var rereadFocus by mutableStateOf<String?>(null); private set
    /** Whether the page on screen is what the server listed. */
    private var loaded = false
    private var loadedOffset = 0
    /** A repeated choice must not replace the original page with its loading screen. */
    private var returnPage: Page? = null
    /** The core may reject a later request without repeating the original refusal. */
    private val refused = mutableMapOf<ClosedFolder, String>()
    private var policy = 0
    private var visible by mutableStateOf(true)
    private var hiddenSet: Long? = null
    private var folderPoll: Job? = null
    var address by mutableStateOf("")
    var allowHttp by mutableStateOf(false)

    var presentation by mutableStateOf<Presentation?>(null); private set
    var phase by mutableStateOf(Phase.LOADING); private set
    var refusal by mutableStateOf<String?>(null); private set
    var failure by mutableStateOf<Failure?>(null); private set

    /** Counts every video that opens or closes. */
    var opens = 0L; private set
    var transport: Transport? = null; private set
    /** Told at once, also while nothing draws the screen. */
    var onPresentation: (Presentation?) -> Unit = {}
    var onPlaybackChange: () -> Unit = {}
    /** The film plays or loads. While it is paused the TV may go to sleep. */
    var awake by mutableStateOf(false); private set
    private var streamOwner: Presentation? = null
    private var stopping: Job? = null

    // Account

    suspend fun start() {
        if (started) return
        started = true
        val grant = try {
            store.load() ?: return
        } catch (_: Exception) {
            saved = true
            error = "Could not read the saved sign-in. Forget this account and use Quick Connect."
            return
        }
        saved = true
        address = grant.server
        val current = begin("Checking server and account…")
        val reply = send(action("restore", "server" to grant.server, "credential" to grant.credential))
        if (accept(reply, current)) signedIn(reply, remember = false)
    }

    /** A saved sign-in that could not be checked, for example before the network was up. */
    val disconnected get() = saved && user == null && status == null

    suspend fun retry() {
        stopFolderPolling()
        val current = begin("Reconnecting…")
        send(action("disconnect"))
        if (current != epoch) return
        clearAccount()
        status = null
        started = false
        start()
    }

    /** Quick Connect: show a code and ask until somebody approved it. */
    suspend fun pair() {
        stopFolderPolling()
        val current = begin("Requesting a code…")
        var reply = send(action("connect", "server" to address.trim(), "allow_lan_http" to allowHttp))
        repeat(36) {
            if (!accept(reply, current)) return
            if (reply.user != null) return paired(reply)
            code = reply.code ?: return expirePairing()
            status = "Waiting for approval…"
            delay(5_000)
            if (current != epoch) return
            reply = send(action("poll"))
        }
        if (current != epoch) return
        if (reply.user != null) paired(reply) else expirePairing()
    }

    private suspend fun paired(reply: Reply) {
        code = null
        signedIn(reply, remember = true)
    }

    private suspend fun expirePairing() {
        signOut()
        error = "Quick Connect timed out. Request another code."
    }

    suspend fun signOut() {
        val current = begin("Signing out…")
        clearAccount()
        forget("Could not remove the saved account.")
        send(action("logout"))
        if (current == epoch) status = null
    }

    private fun forget(problem: String) {
        try {
            store.save(null)
            saved = false
        } catch (_: Exception) {
            warning = problem
        }
    }

    private fun clearAccount() {
        presentation?.let(::closeVideo)
        user = null
        code = null
        warning = null
        clearLibrary()
    }

    private fun clearLibrary() {
        stopFolderPolling()
        hiddenSet = null
        libraries = emptyList()
        path = emptyList()
        entries = emptyList()
        nextOffset = null
        focusedRow = null
        rereadFocus = null
        loaded = false
        loadedOffset = 0
        returnPage = null
        refused.clear()
        policy += 1
    }

    private suspend fun signedIn(reply: Reply, remember: Boolean) {
        user = reply.user
        if (user == null) {
            error = "Jellyfin did not provide a user."
            return
        }
        refresh(remember)
    }

    // Library

    suspend fun refresh(remember: Boolean = false) {
        val current = begin("Loading libraries…")
        val selected = path.firstOrNull()?.id
        clearLibrary()
        val result = send(
            action(
                "visibility", "private_libraries" to JSONArray(), "show_adult" to false,
                "libraries" to true, "check_folders" to true,
            ),
        )
        if (!accept(result, current)) return
        val roots = result.libraries
        if (roots == null) {
            error = "Jellyfin did not return a library list."
            return
        }
        if (roots.isNotEmpty()) status = "Checking Jellyfin folders…"
        // Without HTTPS the sign-in lasts for this session only. The core refuses to keep it too.
        if (remember && mayKeep(address.trim())) {
            val grant = send(action("credential"))
            if (current != epoch) return
            try {
                store.save(Grant(checkNotNull(grant.server), checkNotNull(grant.credential)))
                saved = true
            } catch (_: Exception) {
                warning = "Could not save this connection. Sign in again next time."
            }
        }
        val root = roots.find { it.id == selected } ?: roots.firstOrNull() ?: return
        if (!waitForFolders(current)) return
        libraries = roots
        open(listOf(root))
    }

    /** Before the first page, only an actively running scan can hold up browsing. */
    private suspend fun waitForFolders(current: Int): Boolean {
        while (current == epoch) {
            val reply = send(action("folders"))
            if (current != epoch) return false
            if (reply.error != null) return accept(reply, current)
            when (reply.folders) {
                "ready" -> return true
                "loading" -> delay(FOLDER_POLL_MS)
                "later" -> {
                    val wait = retryDelay(reply) ?: return accept(Reply.unreadable, current)
                    hiddenSet = reply.hiddenSet
                    folderStatus = "Some Jellyfin folders are still being checked."
                    followFolders(wait)
                    return true
                }
                else -> return accept(Reply.unreadable, current)
            }
        }
        return false
    }

    private fun retryDelay(reply: Reply): Long? = reply.again?.takeIf { it > 0 }?.times(1_000L)

    private fun stopFolderPolling() {
        folderPoll?.cancel()
        folderPoll = null
        folderStatus = null
    }

    /** The process also serves phones while the activity is away. */
    private fun followFolders(wait: Long) {
        folderPoll = scope.launch {
            var after = wait
            while (true) {
                delay(after)
                snapshotFlow { !visible || presentation == null }.first { it }
                val reply = send(action("folders"))
                ensureActive()
                if (reply.folders == "ready" || reply.expired) {
                    folderStatus = null
                    val set = reply.hiddenSet
                    if (set != null && set != hiddenSet) {
                        // Only the activity's re-read needs the activity to be on screen.
                        snapshotFlow { visible && status == null && presentation == null }.first { it }
                        load(path, 0, reread = true)
                        ensureActive()
                        hiddenSet = set
                    }
                    return@launch
                }
                after = when (reply.folders) {
                    "loading" -> FOLDER_POLL_MS
                    else -> retryDelay(reply) ?: wait.coerceAtLeast(FOLDER_POLL_MS)
                }
            }
        }
    }

    suspend fun open(destination: List<Item>, offset: Int = 0) {
        load(destination, offset)
    }

    private class Page(
        val path: List<Item>,
        val entries: List<Item>,
        val next: Int?,
        val loaded: Boolean,
        val offset: Int,
    )

    /** Returns whether nothing else was asked for in the meantime. */
    private suspend fun load(destination: List<Item>, offset: Int, reread: Boolean = false): Boolean {
        val root = destination.firstOrNull() ?: return false
        val parent = destination.last()
        if (root !in libraries || !parent.folder) return false
        val asked = policy
        val folder = ClosedFolder(root.id, parent.id)
        val alreadyClosed = folder in refused
        val previous = returnPage?.takeIf { destination == path }
            ?: Page(path, entries, nextOffset, loaded, loadedOffset)
        val previousError = error
        val current = if (reread) epoch else begin("Loading ${parent.title}…")
        if (!reread) {
            rereadFocus = null
            returnPage = previous
            path = destination
            if (offset == 0) entries = emptyList()
            nextOffset = null
            loaded = false
        }
        suspend fun read(at: Int) = send(
            action(
                "children", "root" to root.id, "parent" to parent.id, "offset" to at,
                "music" to (root.collection?.lowercase() == "music"),
            ),
        )
        var at = offset
        var reply = read(at)
        if (reread) {
            // Follow the old page range even when filtering changes how many rows fit into it.
            val rows = mutableListOf<Item>()
            while (current == epoch && reply.error == null) {
                val page = reply.entries ?: break
                rows += page
                val next = reply.nextOffset
                if (at >= previous.offset || next == null || next <= at) {
                    reply = reply.copy(entries = rows)
                    break
                }
                at = next
                reply = read(at)
            }
            // A normal load owns navigation. A re-read also leaves keyed rows in place for focus.
            if (presentation != null) {
                snapshotFlow { presentation == null || current != epoch }.first { it }
            }
            currentCoroutineContext().ensureActive()
            if (current != epoch) return false
            if (reply.error != null || reply.entries == null) {
                entries = emptyList()
                nextOffset = null
                loaded = false
                loadedOffset = 0
            }
        }
        if (asked == policy && reply.accessDenied && !reply.expired && reply.error != null) {
            for (closed in reply.closed + folder) refused[closed] = reply.error
        }
        if (current != epoch) return false
        returnPage = null
        if (!accept(reply, current)) {
            // An overtaken parent request can close this child while it loads.
            if (!reply.accessDenied && alreadyClosed) return true
            val message = refused[folder] ?: return true
            error = message
            return goBack(previous, message)
        }
        val page = reply.entries
        if (page == null) {
            error = "Jellyfin did not return the folder contents."
            return true
        }
        if (reread && !previous.loaded && error == previousError) error = null
        for (item in page + parent) refused.remove(ClosedFolder(root.id, item.id))
        if (reread) {
            rereadFocus = focusedRow?.let { restoredFocus(previous.entries, page, it) }
        }
        entries = if (offset == 0) page.distinctBy(Item::id) else (entries + page).distinctBy(Item::id)
        nextOffset = reply.nextOffset
        loaded = true
        loadedOffset = at
        return true
    }

    fun clearRereadFocus() {
        rereadFocus = null
    }

    /** Use the nearest surviving old row, preferring the following row at the same distance. */
    private fun restoredFocus(before: List<Item>, after: List<Item>, focused: String): String? {
        val position = before.indexOfFirst { it.id == focused }
        if (position == -1) return null
        if (after.isEmpty()) return ""
        val remaining = after.mapTo(hashSetOf(), Item::id)
        if (focused in remaining) return focused
        for (distance in 1 until before.size) {
            val following = before.getOrNull(position + distance)?.id
            if (following != null && following in remaining) return following
            val preceding = before.getOrNull(position - distance)?.id
            if (preceding != null && preceding in remaining) return preceding
        }
        return after[position.coerceAtMost(after.lastIndex)].id
    }

    /**
     * The server refused a folder. Only what the core has closed with it goes. The viewer is again
     * where they chose it, and the library is asked for again when it is opened.
     */
    private suspend fun goBack(page: Page, message: String): Boolean {
        val root = page.path.firstOrNull()?.id
        fun gone(item: Item) = root != null && ClosedFolder(root, item.id) in refused
        val open = page.path.takeWhile { !gone(it) }
        path = open
        if (open.size == page.path.size && (page.loaded || open.isEmpty())) {
            entries = page.entries.filter { !it.folder || !gone(it) }
            nextOffset = page.next
            loaded = page.loaded
            loadedOffset = page.offset
            return true
        }
        entries = emptyList()
        nextOffset = null
        if (open.isEmpty()) return true
        if (!load(open, 0)) return false
        // The page above can have an error of its own.
        if (user != null && error == null) error = message
        return true
    }

    private fun begin(message: String): Int {
        epoch += 1
        error = null
        status = message
        return epoch
    }

    /** False when something newer began, or when the server refused. */
    private fun accept(reply: Reply, current: Int): Boolean {
        if (current != epoch) return false
        status = null
        val message = reply.error ?: return true
        code = null
        if (reply.expired) {
            clearAccount()
            forget("Could not remove the expired connection.")
        }
        error = message
        return false
    }

    // Playback

    fun play(item: Item) {
        if (user == null || status != null || presentation != null || item.video == null || item !in entries) return
        present(item)
    }

    /** Replaces the video on screen, if there is one. */
    fun present(item: Item, start: Double = 0.0) {
        presentation?.let(::closeVideo)
        phase = Phase.LOADING
        failure = null
        refusal = null
        change(Presentation(item, start))
    }

    private fun change(next: Presentation?) {
        presentation = next
        opens += 1
        transport = null
        onPresentation(next)
        playbackChanged()
    }

    /** The loopback manifest, or null after a failure or when the video is gone. */
    suspend fun stream(request: Presentation): String? {
        stopping?.join()
        val video = request.item.video
        if (presentation !== request || streamOwner != null || video == null) return null
        streamOwner = request
        val tv = formats()
        if (presentation !== request) return null
        suspend fun ask() = send(
            action("tvplay", "id" to video.id, "start" to request.start, "safe" to request.safe, "tv" to tv),
        )
        val reply = if (request.returning) askUntilTheNetworkIsBack(request, ::ask) else ask()
        if (presentation !== request) return null
        request.copied = reply.copied
        if (reply.expired || reply.accessDenied) {
            closeVideo(request)
            // Only this video is closed to the account, not the list that it is in.
            if (reply.expired) accept(reply, epoch) else error = reply.error
            return null
        }
        val url = if (reply.error == null) loopbackManifest(reply.stream) else null
        if (url == null) {
            refusal = reply.error.takeIf { reply.policyRefusal }
            fail(request, Failure.OPEN)
        }
        return url
    }

    private suspend fun askUntilTheNetworkIsBack(request: Presentation, ask: suspend () -> Reply): Reply {
        var last = Reply.unreadable
        withTimeoutOrNull(RETURN_MS) {
            while (presentation === request) {
                last = ask()
                if (last.error == null || last.expired || last.accessDenied || last.policyRefusal) break
                delay(1_000)
            }
        }
        return last
    }

    fun attach(transport: Transport, request: Presentation) {
        if (presentation !== request || phase == Phase.AWAY) return
        this.transport = transport
        playbackChanged()
    }

    /** The player started, stopped or moved. */
    fun playbackChanged() {
        transport?.duration?.let { presentation?.duration = it }
        awake = presentation?.let {
            phase != Phase.FAILED && phase != Phase.AWAY && !(transport?.paused ?: it.paused)
        } ?: false
        onPlaybackChange()
    }

    /** The first picture is on the screen. */
    fun showing(request: Presentation) {
        if (presentation !== request || phase != Phase.LOADING) return
        phase = Phase.SHOWING
        request.seen = true
        request.returning = false
        playbackChanged()
    }

    /** Once for each video: a copy failed at this place, so the encoded film opens there. */
    fun encodeInstead(request: Presentation, position: Double): Boolean {
        if (presentation !== request || phase == Phase.AWAY || !request.copied || request.safe) return false
        request.safe = true
        request.start = position
        phase = Phase.LOADING
        transport = null
        releaseStream(request)
        playbackChanged()
        return true
    }

    /** `position` is where it was, or was going. Without one nothing has played. */
    fun fail(request: Presentation, why: Failure, position: Double = request.start) {
        if (presentation !== request || phase == Phase.FAILED || phase == Phase.AWAY) return
        request.start = position
        phase = Phase.FAILED
        failure = why
        transport = null
        releaseStream(request)
        playbackChanged()
    }

    fun tryAgain(request: Presentation) {
        if (presentation !== request) return
        present(request.item, request.start)
        presentation?.seen = request.seen
        presentation?.duration = request.duration
    }

    /** The app leaves the screen. The decoder and the server's conversion go back at once. A film
     * that never showed a picture was not opened yet, and does not come back by itself. */
    fun leave() {
        visible = false
        val film = presentation ?: return
        if (phase == Phase.FAILED || phase == Phase.AWAY) return
        if (!film.seen) return closeVideo(film)
        transport?.let {
            film.start = it.position
            film.duration = it.duration ?: film.duration
        }
        film.paused = true
        phase = Phase.AWAY
        transport = null
        onPresentation(null)
        releaseStream(film)
        playbackChanged()
    }

    /** The app is on the screen again: the film opens where it was, paused unless a phone asked. */
    fun comeBack() {
        visible = true
        val film = presentation ?: return
        if (phase != Phase.AWAY) return
        phase = Phase.LOADING
        film.returning = true
        onPresentation(film)
        playbackChanged()
    }

    fun closeVideo(request: Presentation) {
        if (presentation !== request) return
        releaseStream(request)
        change(null)
    }

    /** The server may stop converting. The next video waits for that. */
    private fun releaseStream(request: Presentation) {
        if (streamOwner !== request) return
        streamOwner = null
        val previous = stopping
        stopping = scope.launch {
            previous?.join()
            send(action("tvstop"))
        }
    }

    // Phone

    /** Play what a phone chose by its id. It replaces what plays. Returns one sentence or null. */
    suspend fun playChosen(id: String, start: Double, wanted: () -> Boolean): String? {
        if (user == null) return SIGN_IN
        val before = opens
        val library = policy
        val reply = send(action("row", "id" to id))
        if (!wanted() || before != opens || library != policy || user == null) return REPLACED
        val row = reply.rows?.firstOrNull()
        if (reply.error != null || row == null) return "This list is out of date. Open it again."
        present(row, if (start.isFinite()) maxOf(0.0, start) else 0.0)
        return null
    }

    companion object {
        private fun mayKeep(address: String) =
            !address.startsWith("http://", ignoreCase = true) || address.startsWith("http://127.0.0.1:")

        private const val FOLDER_POLL_MS = 250L
        const val RETURN_MS = 15_000L
        const val SIGN_IN = "Sign in to Jellyfin on the TV."
        const val REPLACED = "Something else was chosen on the TV."

        internal fun action(name: String, vararg fields: Pair<String, Any>) =
            JSONObject().put("action", name).apply { fields.forEach { (key, value) -> put(key, value) } }
    }
}

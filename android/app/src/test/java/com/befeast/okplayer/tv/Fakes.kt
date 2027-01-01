package com.befeast.okplayer.tv

import kotlinx.coroutines.CoroutineScope
import org.json.JSONObject

class MemoryGrants(var grant: Grant? = null) : GrantStore {
    override fun load() = grant
    override fun save(grant: Grant?) {
        this.grant = grant
    }
}

class FakeTransport(override var position: Double = 0.0) : Transport {
    override var duration: Double? = 5400.0
    override var paused = false
    override fun pause(on: Boolean) {
        paused = on
    }
    override fun seek(seconds: Double) {
        position = seconds
    }
}

/** Answers as the core does, for one library with one film. */
class FakeCore(scope: CoroutineScope, val store: MemoryGrants = MemoryGrants()) {
    val requests = mutableListOf<JSONObject>()
    val actions get() = requests.map { it.getString("action") }
    val replies = mutableMapOf<String, (JSONObject) -> Reply>(
        "connect" to { Reply(user = "Ada") },
        "restore" to { Reply(user = "Ada") },
        "visibility" to { Reply(libraries = listOf(MOVIES)) },
        "folders" to { Reply(folders = "ready") },
        "children" to { Reply(entries = listOf(FILM)) },
        "credential" to { Reply(server = "https://example.org", credential = "opaque") },
        "row" to { request ->
            listOf(FILM, EPISODE).find { it.id == request.getString("id") }
                ?.let { Reply(rows = listOf(it)) } ?: Reply(error = "Unknown")
        },
        "tvplay" to { Reply(stream = "http://127.0.0.1:4810/test/master.m3u8", copied = true) },
    )
    var beforeReply: suspend (JSONObject) -> Unit = {}
    var tv = JSONObject().put("aac", 8)
    val session = Session(store, scope, { tv }) { request ->
        requests += request
        beforeReply(request)
        replies[request.getString("action")]?.invoke(request) ?: Reply()
    }

    companion object {
        val MOVIES = Item("movies", "Movies", "CollectionFolder", true, "movies")
        val FILM = Item("film", "Last Local", "Movie", false, null, Video("film", year = 2025))
        val EPISODE = Item("episode", "Arrival", "Episode", false, null, Video("episode", "Space", 1, 3))
    }
}

class FakeServer : RemoteServer {
    var running = false
    var problem: String? = null
    var addresses = emptyList<String>()
    val states = mutableListOf<JSONObject>()
    val cancelled = mutableListOf<String>()
    val events = mutableListOf<PhoneEvent>()
    override fun start() = problem.also { running = it == null }
    override fun stop() {
        running = false
    }
    override fun service() = if (!running) null else {
        RemoteServer.Service(44650, addresses, "_okplayer._tcp", mapOf("platform" to "androidtv"))
    }
    override fun publish(state: String) {
        states += JSONObject(state)
    }
    override fun setPresence(name: String, addresses: List<String>) {
        this.addresses = addresses
    }
    override fun cancelPairing(id: String) {
        cancelled += id
    }
    override fun phones() = emptyList<Phone>()
    override fun removePhone(id: String): String? = null
    override fun drain() = events.toList().also { events.clear() }
}

class FakeAnnouncer : Announcer {
    var name: String? = null
    override fun announce(name: String, service: RemoteServer.Service, onName: (String?) -> Unit) {
        this.name = name
        onName(name)
    }
    override fun withdraw() {
        name = null
    }
}

class MemorySwitch(override var enabled: Boolean = false) : SwitchStore

/** Android's side: a service that starts when asked, and a window that comes when it may. */
class FakeStage : Stage {
    lateinit var remote: PhoneRemote
    override var visible = false
    override var canOpen = true
    var opened = 0
    /** False: the window never comes. */
    var appears = true
    override fun open() {
        opened += 1
        visible = appears
        if (appears) remote.appeared()
    }
    override fun startService() = remote.setServing(true)
    override fun stopService() = remote.setServing(false)
}

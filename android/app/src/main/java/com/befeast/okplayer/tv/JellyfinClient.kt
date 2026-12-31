package com.befeast.okplayer.tv

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext
import org.json.JSONException
import org.json.JSONObject

/** The core's Jellyfin client. One request at a time, never on the main thread. */
@OptIn(ExperimentalCoroutinesApi::class)
class JellyfinClient internal constructor(
    internal val handle: Long = Native.jellyfinNew(),
    private val ahead: (Long, ByteArray) -> ByteArray? = Native::jellyfinAhead,
    private val requestCore: (Long, ByteArray) -> ByteArray? = Native::jellyfinRequest,
) {
    private val admission = Dispatchers.IO.limitedParallelism(1)
    private val worker = Dispatchers.IO.limitedParallelism(1)

    suspend fun send(request: JSONObject): Reply = coroutineScope {
        // Notify the core of sign-out even while the worker waits for a server. Queue the
        // blocking calls in the same order, but await them outside the admission queue.
        val pending = withContext(admission) {
            val text = request.toString()
            val bytes = text.encodeToByteArray()
            val answer = ahead(handle, bytes)?.decodeToString()
            val outgoing = if (answer == null) bytes else try {
                val reply = JSONObject(answer)
                if (!reply.has("ask")) return@withContext CompletableDeferred(Reply.parse(answer))
                JSONObject(text).put("ask", reply.getLong("ask")).toString().encodeToByteArray()
            } catch (_: JSONException) {
                return@withContext CompletableDeferred(Reply.unreadable)
            }
            this@coroutineScope.async(worker) {
                requestCore(handle, outgoing)?.let { Reply.parse(it.decodeToString()) } ?: Reply.unreadable
            }
        }
        pending.await()
    }
}

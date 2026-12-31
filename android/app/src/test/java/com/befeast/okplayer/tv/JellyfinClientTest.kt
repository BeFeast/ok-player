package com.befeast.okplayer.tv

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class JellyfinClientTest {
    @Test
    fun aFinalAnswerDoesNotReachTheServer() = runBlocking {
        val client = JellyfinClient(1, { _, _ -> """{"error":"Denied"}""".encodeToByteArray() }) { _, _ ->
            error("A final answer must not be sent again")
        }
        assertEquals("Denied", client.send(Session.action("visibility")).error)
    }

    @Test
    fun logoutReachesTheCoreWhileTheServerIsSilent() = runBlocking {
        val waiting = CompletableDeferred<Unit>()
        val ended = CompletableDeferred<Unit>()
        val release = CountDownLatch(1)
        val sent = mutableListOf<String>()
        val client = JellyfinClient(1, { _, bytes ->
            when (JSONObject(bytes.decodeToString()).getString("action")) {
                "logout" -> {
                    ended.complete(Unit)
                    """{"ask":41}""".encodeToByteArray()
                }
                else -> null
            }
        }) { _, bytes ->
            val request = JSONObject(bytes.decodeToString())
            val action = request.getString("action")
            sent += action
            if (action == "tvplay") {
                waiting.complete(Unit)
                check(release.await(10, TimeUnit.SECONDS))
            } else {
                assertEquals(41, request.getInt("ask"))
            }
            "{}".encodeToByteArray()
        }
        val film = async { client.send(Session.action("tvplay")) }
        waiting.await()
        val logout = async { client.send(Session.action("logout")) }
        try {
            assertTrue("logout waited behind tvplay", withTimeoutOrNull(2_000) { ended.await() } != null)
            assertEquals(listOf("tvplay"), sent)
        } finally {
            release.countDown()
        }
        film.await()
        logout.await()
        assertEquals(listOf("tvplay", "logout"), sent)
    }
}

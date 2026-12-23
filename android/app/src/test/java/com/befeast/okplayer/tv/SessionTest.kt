package com.befeast.okplayer.tv

import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class SessionTest {
    @Test
    fun quickConnectShowsTheCodeUntilItIsApprovedAndOpensTheFirstLibrary() = runTest {
        val core = FakeCore(this)
        var polls = 0
        core.replies["connect"] = { Reply(code = "123456") }
        core.replies["poll"] = {
            assertEquals("123456", core.session.code)
            if (++polls < 3) Reply(code = "123456") else Reply(user = "Ada")
        }
        core.session.address = "https://example.org"
        core.session.pair()
        assertEquals(3, polls)
        assertNull(core.session.code)
        assertEquals("Ada", core.session.user)
        assertEquals(listOf(FakeCore.FILM), core.session.entries)
        assertEquals(Grant("https://example.org", "opaque"), core.store.grant)
        // The policy is in place before the sign-in is kept or a folder is read.
        assertEquals(listOf("visibility", "credential", "children"), core.actions.takeLast(3))
        assertFalse(core.requests.first { it.getString("action") == "visibility" }.getBoolean("show_adult"))
    }

    @Test
    fun aSignInWithoutHttpsIsNeverKept() = runTest {
        for (address in listOf("http://192.0.2.4:8096", " HTTP://192.0.2.4")) {
            val core = FakeCore(this)
            core.session.address = address
            core.session.pair()
            assertEquals("Ada", core.session.user)
            assertNull(core.store.grant)
            assertFalse("credential" in core.actions)
        }
    }

    @Test
    fun aCodeNobodyApprovesEnds() = runTest {
        val core = FakeCore(this)
        core.replies["connect"] = { Reply(code = "123456") }
        core.replies["poll"] = { Reply(code = "123456") }
        core.session.pair()
        assertNull(core.session.code)
        assertNull(core.session.user)
        assertEquals("Quick Connect timed out. Request another code.", core.session.error)
    }

    @Test
    fun anUnreachableServerKeepsTheSignInAndAnExpiredOneForgetsIt() = runTest {
        val core = FakeCore(this, MemoryGrants(Grant("https://example.org", "opaque")))
        core.replies["restore"] = { Reply(error = "Offline") }
        core.session.start()
        assertNotNull(core.store.grant)
        assertEquals("Offline", core.session.error)
        core.replies["restore"] = { Reply(error = "Expired", expired = true) }
        core.session.retry()
        assertNull(core.store.grant)
        assertFalse(core.session.saved)
    }

    @Test
    fun aDeniedFolderClearsWhatWasShown() = runTest {
        val core = FakeCore(this)
        core.session.pair()
        assertEquals(1, core.session.entries.size)
        core.replies["children"] = { Reply(error = "Access denied", accessDenied = true) }
        core.session.open(listOf(FakeCore.MOVIES))
        assertTrue(core.session.libraries.isEmpty() && core.session.entries.isEmpty())
    }

    @Test
    fun aSecondVideoWaitsUntilTheFirstStreamIsGivenBack() = runTest {
        val core = FakeCore(this)
        core.session.pair()
        core.session.play(FakeCore.FILM)
        val first = core.session.presentation!!
        assertNotNull(core.session.stream(first))
        core.session.present(FakeCore.EPISODE)
        val second = core.session.presentation!!
        assertNotNull(core.session.stream(second))
        assertEquals(listOf("tvplay", "tvstop", "tvplay"), core.actions.takeLast(3))
        // A late player or screen of the first one changes nothing.
        core.session.attach(FakeTransport(), first)
        core.session.fail(first, Failure.STREAM)
        core.session.closeVideo(first)
        assertNull(core.session.transport)
        assertSame(second, core.session.presentation)
        core.session.closeVideo(second)
        advanceUntilIdle()
        assertEquals("tvstop", core.actions.last())
    }

    @Test
    fun onlyTheLoopbackManifestReachesThePlayer() = runTest {
        for (url in listOf(
            "https://example.org/master.m3u8", "http://127.0.0.1.example.org:1/master.m3u8",
            "http://127.0.0.1:1/a/master.m3u8?api_key=x", "http://a@127.0.0.1:1/master.m3u8", "http://127.0.0.1:1/x.ts",
        )) assertNull(url, loopbackManifest(url))
        val core = FakeCore(this)
        core.session.pair()
        core.replies["tvplay"] = { Reply(stream = "https://example.org/master.m3u8") }
        core.session.play(FakeCore.FILM)
        assertNull(core.session.stream(core.session.presentation!!))
        assertEquals(Failure.OPEN, core.session.failure)
    }

    @Test
    fun repliesOfTheCoreAreReadAndNullsStayNull() {
        val reply = Reply.parse(
            """{"entries":[{"id":"1","title":"Arrival","kind":"Episode","folder":false,"collection":null,
            "video":{"id":"1","series":"Space","season":1,"episode":3,"year":null}}],"nextOffset":null,"error":null}""",
        )
        assertNull(reply.error)
        assertNull(reply.nextOffset)
        val item = reply.entries!!.single()
        assertNull(item.collection)
        assertEquals("Space · S1 E3", item.video!!.episodeLabel)
        assertEquals(Reply.unreadable, Reply.parse("<html>"))
    }
}

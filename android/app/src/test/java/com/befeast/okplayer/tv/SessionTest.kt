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
    fun aDeniedFolderClosesAloneAndTheOtherLibrariesStay() = runTest {
        val core = FakeCore(this)
        val shows = Item("shows", "Shows", "CollectionFolder", true, "tvshows")
        val libraries = listOf(FakeCore.MOVIES, shows)
        core.replies["visibility"] = { Reply(libraries = libraries) }
        core.replies["children"] = { Reply(entries = listOf(FakeCore.FILM), nextOffset = 1) }
        core.session.pair()
        assertEquals(1, core.session.entries.size)
        core.replies["children"] = { request ->
            if (request.getString("root") == "movies") Reply(error = "Access denied", accessDenied = true)
            else Reply(entries = listOf(FakeCore.EPISODE))
        }
        // More of a folder that was closed meanwhile takes away what it showed before.
        core.session.open(listOf(FakeCore.MOVIES), 1)
        assertEquals("Access denied", core.session.error)
        assertTrue(core.session.entries.isEmpty())
        assertNull(core.session.nextOffset)
        assertEquals(libraries, core.session.libraries)
        assertEquals(listOf(FakeCore.MOVIES), core.session.path)
        core.session.open(listOf(shows))
        assertNull(core.session.error)
        assertEquals(listOf(FakeCore.EPISODE), core.session.entries)
    }

    @Test
    fun aDeniedVideoClosesAloneAndTheListStays() = runTest {
        val core = FakeCore(this)
        core.session.pair()
        core.session.play(FakeCore.FILM)
        core.replies["tvplay"] = { Reply(error = "Access denied", accessDenied = true) }
        assertNull(core.session.stream(core.session.presentation!!))
        assertNull(core.session.presentation)
        assertEquals("Access denied", core.session.error)
        assertEquals(listOf(FakeCore.MOVIES), core.session.libraries)
        assertEquals(listOf(FakeCore.FILM), core.session.entries)
        assertNotNull(core.session.user)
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
    fun aCopyThatFailsIsEncodedOnceFromTheSamePlace() = runTest {
        val core = FakeCore(this)
        core.session.pair()
        core.session.present(FakeCore.FILM, 30.0)
        val shown = core.session.presentation!!
        val opens = core.session.opens
        assertNotNull(core.session.stream(shown))
        core.session.attach(FakeTransport(), shown)
        core.session.showing(shown)
        assertTrue(core.session.encodeInstead(shown, 42.5))
        // For the phone it is the same video, opening again.
        assertSame(shown, core.session.presentation)
        assertEquals(opens, core.session.opens)
        assertEquals(HostState.Status.OPENING, core.session.hostState().status)
        assertNotNull(core.session.stream(shown))
        assertEquals(listOf("tvplay", "tvstop", "tvplay"), core.actions.takeLast(3))
        val asked = core.requests.filter { it.getString("action") == "tvplay" }
        assertEquals(listOf(30.0, 42.5), asked.map { it.getDouble("start") })
        assertEquals(listOf(false, true), asked.map { it.getBoolean("safe") })
        assertTrue(asked.all { it.getJSONObject("tv").getInt("aac") == 8 })
        assertFalse(core.session.encodeInstead(shown, 43.0))
        // Another opening of the film may be copied again.
        core.session.present(FakeCore.FILM)
        assertFalse(core.session.presentation!!.safe)
        assertFalse(core.session.encodeInstead(shown, 1.0))
    }

    @Test
    fun tryAgainOpensWhereTheFilmWasAndTheResumePointWithoutOne() = runTest {
        val core = FakeCore(this)
        core.session.pair()
        core.session.present(FakeCore.FILM, 30.0)
        val never = core.session.presentation!!
        core.session.fail(never, Failure.OPEN)
        core.session.tryAgain(never)
        val played = core.session.presentation!!
        assertEquals(30.0, played.start, 0.0)
        core.session.fail(played, Failure.STREAM, 72.5)
        core.session.tryAgain(never)
        assertSame("an old one", played, core.session.presentation)
        core.session.tryAgain(played)
        assertEquals(72.5, core.session.presentation!!.start, 0.0)
        assertEquals(Phase.LOADING, core.session.phase)
    }

    @Test
    fun aFilmLeftBehindKeepsItsPlaceWithoutAPlayerOrAStreamAndComesBackPaused() = runTest {
        val core = FakeCore(this)
        val session = core.session
        session.pair()
        session.present(FakeCore.FILM, 30.0)
        val film = session.presentation!!
        val players = mutableListOf<Presentation?>()
        session.onPresentation = { players += it }
        assertNotNull(session.stream(film))
        session.attach(FakeTransport(30.0), film)
        session.showing(film)
        session.transport!!.seek(2400.0)
        val opens = session.opens
        session.leave()
        advanceUntilIdle()
        assertEquals("tvstop", core.actions.last())
        assertEquals(listOf<Presentation?>(null), players)
        assertNull(session.transport)
        assertFalse(session.awake)
        assertEquals(HostState(HostState.Status.PAUSED, "Last Local", "film", 2400.0, 5400.0), session.hostState())
        // A late word of the released player.
        assertFalse(session.encodeInstead(film, 1.0))
        session.fail(film, Failure.STREAM, 1.0)
        session.attach(FakeTransport(), film)
        assertEquals(Phase.AWAY, session.phase)
        session.comeBack()
        assertSame(film, players.last())
        assertEquals(opens, session.opens)
        assertTrue(film.paused)
        assertFalse("paused, so the TV may sleep again", session.awake)
        assertNotNull(session.stream(film))
        assertEquals(2400.0, core.requests.last().getDouble("start"), 0.0)
        // Left again before it is back, and then it cannot be opened.
        session.leave()
        session.comeBack()
        core.replies["tvplay"] = { Reply(error = "Offline") }
        assertNull(session.stream(film))
        assertEquals(Phase.FAILED, session.phase)
        session.leave()
        assertEquals("the message stays", Phase.FAILED, session.phase)
        session.tryAgain(film)
        assertEquals(2400.0, session.presentation!!.start, 0.0)
        assertFalse(session.presentation!!.paused)
        session.leave()
        assertEquals("tried again, and left before the picture", Phase.AWAY, session.phase)
    }

    @Test
    fun aFilmThatComesBackWaitsForTheNetworkButNotForLong() = runTest {
        val core = FakeCore(this)
        val session = core.session
        session.pair()
        val good = core.replies["tvplay"]!!
        var asked = 0
        fun offline(times: Int) {
            asked = 0
            core.replies["tvplay"] = { request -> if (++asked > times) good(request) else Reply(error = "Offline") }
        }
        session.present(FakeCore.FILM)
        offline(1)
        assertNull("a film chosen now says so at once", session.stream(session.presentation!!))
        session.present(FakeCore.FILM)
        val film = session.presentation!!
        session.stream(film)
        session.attach(FakeTransport(30.0), film)
        session.showing(film)
        session.leave()
        session.comeBack()
        offline(3)
        assertNotNull(session.stream(film))
        assertEquals(4, asked)
        session.leave()
        session.comeBack()
        offline(1_000)
        val before = testScheduler.currentTime
        assertNull(session.stream(film))
        assertEquals(Phase.FAILED, session.phase)
        assertEquals(Session.RETURN_MS, testScheduler.currentTime - before)
        // The next one says it at once again.
        session.tryAgain(film)
        asked = 0
        assertNull(session.stream(session.presentation!!))
        assertEquals(1, asked)
    }

    @Test
    fun aFilmLeftWithoutAPlayerKeepsItsDuration() = runTest {
        val core = FakeCore(this)
        val session = core.session
        session.pair()
        session.present(FakeCore.FILM)
        val film = session.presentation!!
        session.stream(film)
        session.attach(FakeTransport(30.0), film)
        session.showing(film)
        assertTrue(session.encodeInstead(film, 42.0))
        session.leave()
        assertEquals(5400.0, session.hostState().duration!!, 0.0)
        session.comeBack()
        session.fail(film, Failure.OPEN)
        session.tryAgain(film)
        session.leave()
        assertEquals(5400.0, session.hostState().duration!!, 0.0)
        assertTrue(session.run(PhoneCommand.Seek(100.0)))
    }

    @Test
    fun aFilmThatNeverOpenedOrWhoseAccountIsGoneDoesNotComeBack() = runTest {
        val core = FakeCore(this)
        val session = core.session
        session.pair()
        session.present(FakeCore.FILM, 30.0)
        session.leave()
        assertNull(session.presentation)
        session.present(FakeCore.FILM, 30.0)
        session.attach(FakeTransport(30.0), session.presentation!!)
        session.showing(session.presentation!!)
        session.leave()
        session.signOut()
        session.comeBack()
        assertNull(session.presentation)
    }

    @Test
    fun theTvStaysAwakeOnlyWhileTheFilmPlaysOrLoads() = runTest {
        val core = FakeCore(this)
        core.session.pair()
        assertFalse(core.session.awake)
        core.session.present(FakeCore.FILM)
        assertTrue("loading", core.session.awake)
        val transport = FakeTransport()
        val shown = core.session.presentation!!
        core.session.attach(transport, shown)
        core.session.showing(shown)
        assertTrue("playing", core.session.awake)
        transport.paused = true
        core.session.playbackChanged()
        assertFalse("paused", core.session.awake)
        transport.paused = false
        core.session.playbackChanged()
        assertTrue(core.session.awake)
        core.session.fail(shown, Failure.STREAM)
        assertFalse("failed", core.session.awake)
        core.session.tryAgain(shown)
        assertTrue(core.session.awake)
        core.session.closeVideo(core.session.presentation!!)
        assertFalse("closed", core.session.awake)
    }

    @Test
    fun anEncodedFilmThatFailsIsNotAskedForAgain() = runTest {
        val core = FakeCore(this)
        core.session.pair()
        core.replies["tvplay"] = { Reply(stream = "http://127.0.0.1:4810/test/master.m3u8") }
        core.session.play(FakeCore.FILM)
        val shown = core.session.presentation!!
        assertNotNull(core.session.stream(shown))
        assertFalse(core.session.encodeInstead(shown, 0.0))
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
        assertTrue(Reply.parse("""{"stream":"x","copied":true}""").copied)
        assertFalse(reply.copied)
        assertNull(reply.error)
        assertNull(reply.nextOffset)
        val item = reply.entries!!.single()
        assertNull(item.collection)
        assertEquals("Space · S1 E3", item.video!!.episodeLabel)
        assertEquals(Reply.unreadable, Reply.parse("<html>"))
    }
}

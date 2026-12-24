package com.befeast.okplayer.tv

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class PhoneRemoteTest {
    private val server = FakeServer()
    private val announcer = FakeAnnouncer()
    private val switch = MemorySwitch()
    private val stage = FakeStage()
    private var addresses = listOf("192.0.2.10")

    private fun remote(core: FakeCore, scope: CoroutineScope) =
        PhoneRemote(core.session, server, announcer, switch, stage, scope, { "Living room" }, { addresses })
            .also { stage.remote = it }

    /** Signed in, switched on and on screen. */
    private suspend fun TestScope.ready(core: FakeCore): PhoneRemote {
        core.session.pair()
        return remote(core, backgroundScope).apply {
            stage.visible = true
            setOn(true)
            runCurrent()
        }
    }

    private fun PhoneRemote.receive(json: String) {
        server.events += PhoneEvent.parse(json)
        drain()
    }

    private fun play(id: String, item: String, position: Double = 0.0, resume: Boolean = true) =
        """[{"play":{"id":"$id","title":"","resume":$resume,
            "media":{"source":"jellyfin","item":"$item","position":$position}}}]"""

    private fun pairing(id: String) =
        """[{"show_pairing":{"pairing_id":"$id","client_name":"iPhone","code":"012345","expires_in":60}}]"""

    private fun command(action: String, value: Any? = null) =
        """[{"command":{"action":"$action"${value?.let { ",\"value\":$it" } ?: ""}}}]"""

    private fun Session.show(transport: Transport = FakeTransport()) {
        attach(transport, presentation!!)
        showing(presentation!!)
    }

    @Test
    fun theServerRunsWhileTheSwitchIsOnAlsoWhenTheAppIsClosed() = runTest {
        val remote = remote(FakeCore(this), backgroundScope)
        stage.visible = true
        remote.resume()
        runCurrent()
        assertFalse("off by default", remote.enabled || server.running)
        remote.setOn(true)
        runCurrent()
        assertTrue(server.running && switch.enabled)
        assertEquals("Living room", announcer.name)
        stage.visible = false
        advanceTimeBy(60_000)
        assertTrue("the app is closed", server.running)
        // Android ended the service.
        remote.setServing(false)
        assertFalse(server.running)
        assertNull(announcer.name)
        remote.setOn(false)
        assertFalse(server.running || switch.enabled)
        remote.resume()
        runCurrent()
        assertFalse("a boot with the switch off", server.running)
    }

    @Test
    fun afterABootTheServiceAnswersAndTheSignInIsTriedUntilTheNetworkIsThere() = runTest {
        val core = FakeCore(this, MemoryGrants(Grant("https://example.org", "opaque")))
        core.replies["restore"] = { Reply(error = "Offline") }
        switch.enabled = true
        val remote = remote(core, backgroundScope)
        core.session.start()
        assertTrue(core.session.disconnected)
        remote.resume()
        runCurrent()
        assertTrue(server.running)
        assertNull(core.session.user)
        core.replies["restore"] = { Reply(user = "Ada") }
        advanceTimeBy(PhoneRemote.RECONNECT_SECONDS * 1_000L + 1)
        assertEquals("Ada", core.session.user)
    }

    @Test
    fun aChoiceBringsTheClosedAppToTheFront() = runTest {
        val core = FakeCore(this)
        val remote = ready(core)
        stage.visible = false
        remote.receive(play("a", "film"))
        advanceTimeBy(200)
        assertEquals(1, stage.opened)
        assertEquals("film", core.session.presentation!!.item.id)
        // On screen already: nothing opens again.
        remote.receive(play("b", "episode"))
        runCurrent()
        assertEquals(1, stage.opened)
        // Only a choice does this, not a command.
        core.session.run(PhoneCommand.Stop)
        stage.visible = false
        remote.receive(command("play"))
        runCurrent()
        assertEquals(1, stage.opened)
    }

    @Test
    fun withoutThePermissionTheClosedAppSaysSoAndPlaysNothing() = runTest {
        val core = FakeCore(this)
        val remote = ready(core)
        stage.visible = false
        stage.canOpen = false
        remote.receive(play("a", "film"))
        runCurrent()
        assertEquals(0, stage.opened)
        assertNull(core.session.presentation)
        assertEquals(PhoneRemote.CLOSED, server.states.last().getJSONObject("failed_play").getString("message"))
        remote.receive(pairing("p"))
        assertNull(remote.pairing)
        assertEquals(listOf("p"), server.cancelled)
        // Allowed, but the window does not come.
        stage.canOpen = true
        stage.appears = false
        remote.receive(play("b", "film"))
        advanceTimeBy(PhoneRemote.APPEAR_MS + 200)
        assertNull(core.session.presentation)
        assertEquals("b", server.states.last().getJSONObject("failed_play").getString("id"))
    }

    @Test
    fun aFailedStartIsShownAndTriedAgain() = runTest {
        val remote = remote(FakeCore(this), backgroundScope)
        server.problem = "Could not listen on the network."
        remote.setOn(true)
        runCurrent()
        assertEquals("Could not listen on the network.", remote.problem)
        assertNull(announcer.name)
        server.problem = null
        advanceTimeBy(PhoneRemote.RETRY_MS + 1)
        runCurrent()
        assertNull(remote.problem)
        assertTrue(server.running)
    }

    @Test
    fun aNewAddressIsOfferedAndALostOneIsNot() = runTest {
        ready(FakeCore(this))
        assertEquals(listOf("192.0.2.10"), server.addresses)
        addresses = listOf("192.0.2.11")
        advanceTimeBy(1_001)
        assertEquals(listOf("192.0.2.11"), server.addresses)
    }

    @Test
    fun aPhonesChoicePlaysFromItsResumePointOrTheBeginning() = runTest {
        val core = FakeCore(this)
        val remote = ready(core)
        remote.receive(play("a", "film", 1500.0))
        runCurrent()
        assertEquals("film", core.session.presentation!!.item.id)
        assertEquals(1500.0, core.session.presentation!!.start, 0.0)
        server.states.last().let {
            assertEquals("opening", it.getString("status"))
            assertEquals("Last Local", it.getString("title"))
        }
        core.session.show(FakeTransport(1500.0))
        server.states.last().let {
            assertEquals("playing", it.getString("status"))
            assertEquals(1500.0, it.getDouble("position"), 0.0)
            assertEquals(5400.0, it.getDouble("duration"), 0.0)
            assertTrue(it.getBoolean("can_seek"))
        }
        val source = server.states.last().getLong("source")
        remote.receive(play("b", "film", 1500.0, resume = false))
        runCurrent()
        assertEquals(0.0, core.session.presentation!!.start, 0.0)
        assertTrue("the same film again is a new source", server.states.last().getLong("source") > source)
    }

    @Test
    fun commandsMoveThePlayerAndWhatATvLacksChangesNothing() = runTest {
        val core = FakeCore(this)
        val remote = ready(core)
        assertFalse(core.session.run(PhoneCommand.Pause))
        core.session.present(FakeCore.FILM)
        val transport = FakeTransport()
        core.session.show(transport)
        fun status() = server.states.last().getString("status")
        remote.receive(command("pause"))
        assertEquals("paused", status())
        remote.receive(command("toggle"))
        assertEquals("playing", status())
        remote.receive(command("seek", 600))
        assertEquals(600.0, transport.position, 0.0)
        remote.receive(command("skip", -20))
        assertEquals(580.0, server.states.last().getDouble("position"), 0.0)
        remote.receive(command("skip", -9000))
        assertEquals(0.0, transport.position, 0.0)
        remote.receive(command("seek", 99_999))
        assertEquals(5400.0, transport.position, 0.0)
        val before = server.states.last().toString()
        for (json in listOf(
            command("volume", 20), command("mute", true), command("fullscreen", false),
            command("next"), command("previous"), command("someday", 1),
        )) remote.receive(json)
        assertEquals(JSONObject(before).toString(), server.states.last().toString())
        assertFalse(core.session.run(PhoneCommand.Seek(Double.NaN)))
        remote.receive(command("stop"))
        assertNull(core.session.presentation)
        assertEquals("idle", status())
        assertFalse(server.states.last().has("title"))
    }

    @Test
    fun aRefusedOrReplacedChoiceLeavesTheScreenAlone() = runTest {
        val core = FakeCore(this)
        val remote = ready(core)
        core.session.present(FakeCore.FILM)
        core.session.show()
        val shown = core.session.presentation
        remote.receive(play("a", "gone"))
        runCurrent()
        assertEquals("a", server.states.last().getJSONObject("failed_play").getString("id"))
        assertEquals("playing", server.states.last().getString("status"))
        // A stop that comes right after the choice wins.
        remote.receive(play("b", "episode"))
        remote.receive(command("stop"))
        runCurrent()
        assertNull(core.session.presentation)
        assertNotNull(shown)
        remote.receive("""[{"play":{"id":"c","title":"","resume":true,"media":{"source":"youtube","url":"x"}}}]""")
        assertEquals("c", server.states.last().getJSONObject("failed_play").getString("id"))
        core.session.signOut()
        assertEquals(Session.SIGN_IN, core.session.playChosen("film", 0.0) { true })
    }

    @Test
    fun aChoiceDoesNotOpenAfterSomebodyLeftTheApp() = runTest {
        val core = FakeCore(this)
        val remote = ready(core)
        val row = core.replies["row"]!!
        core.replies["row"] = { request -> row(request).also { stage.visible = false } }
        remote.receive(play("a", "film"))
        runCurrent()
        assertNull(core.session.presentation)
        assertEquals(PhoneRemote.LEFT, server.states.last().getJSONObject("failed_play").getString("message"))
        // The next choice brings the app back.
        core.replies["row"] = row
        remote.receive(play("b", "film"))
        advanceTimeBy(200)
        assertEquals("film", core.session.presentation!!.item.id)
    }

    /** A film that played at 1500 s when somebody pressed Home. */
    private suspend fun TestScope.leftBehind(core: FakeCore): PhoneRemote = ready(core).also {
        core.session.present(FakeCore.FILM, 1500.0)
        core.session.show(FakeTransport(1500.0))
        stage.visible = false
        core.session.leave()
    }

    @Test
    fun aPhonePlaysTheFilmLeftBehind() = runTest {
        for (action in listOf("play", "toggle")) {
            val core = FakeCore(this)
            val remote = leftBehind(core)
            val film = core.session.presentation!!
            val before = stage.opened
            remote.receive(command("seek", 600))
            remote.receive(command("skip", -20))
            remote.receive(command("skip", -9000))
            remote.receive(command("seek", 700))
            server.states.last().let {
                assertEquals("paused", it.getString("status"))
                assertEquals(700.0, it.getDouble("position"), 0.0)
                assertTrue(it.getBoolean("can_seek"))
            }
            assertEquals("moving it opens nothing", before, stage.opened)
            remote.receive(command(action))
            runCurrent()
            assertEquals(before + 1, stage.opened)
            assertSame(film, core.session.presentation)
            assertEquals(Phase.LOADING, core.session.phase)
            assertFalse("it really plays", film.paused)
            assertEquals(700.0, film.start, 0.0)
        }
    }

    @Test
    fun aFilmLeftBehindComesBackPausedWhenTheAppMayNotOpenOrTheWishIsOver() = runTest {
        val core = FakeCore(this)
        val remote = leftBehind(core)
        fun status() = server.states.last().getString("status")
        stage.canOpen = false
        remote.receive(command("play"))
        runCurrent()
        assertEquals("error", status())
        assertEquals(PhoneRemote.CLOSED, server.states.last().getString("message"))
        advanceTimeBy(PhoneRemote.TOLD_MS + 1)
        assertEquals("paused", status())
        assertTrue(core.session.presentation!!.paused)
        // It may open, but the window does not come before somebody changes their mind.
        stage.canOpen = true
        stage.appears = false
        for (action in listOf("pause", "toggle")) {
            remote.receive(command("play"))
            advanceTimeBy(500)
            assertFalse(core.session.presentation!!.paused)
            remote.receive(command(action))
            advanceTimeBy(500)
            assertTrue(action, core.session.presentation!!.paused)
        }
        remote.receive(command("play"))
        advanceTimeBy(500)
        remote.receive(play("a", "gone"))
        assertTrue(core.session.presentation!!.paused)
        advanceTimeBy(PhoneRemote.APPEAR_MS + 200)
        stage.visible = true
        remote.appeared()
        assertEquals(Phase.LOADING, core.session.phase)
        assertTrue(core.session.presentation!!.paused)
        remote.receive(command("stop"))
        assertNull(core.session.presentation)
    }

    @Test
    fun playRightAfterAChoiceDoesNotCancelIt() = runTest {
        val core = FakeCore(this)
        val remote = leftBehind(core)
        stage.appears = false
        remote.receive(play("a", "episode"))
        remote.receive(command("play"))
        advanceTimeBy(500)
        stage.visible = true
        remote.appeared()
        advanceTimeBy(200)
        assertEquals("episode", core.session.presentation!!.item.id)
        assertFalse(core.session.presentation!!.paused)
    }

    @Test
    fun aPhoneIsHeardWhileTheFilmOpensAgain() = runTest {
        val core = FakeCore(this)
        val remote = leftBehind(core)
        val film = core.session.presentation!!
        stage.visible = true
        remote.appeared()
        assertTrue(film.paused)
        for ((action, paused) in listOf("play" to false, "pause" to true, "toggle" to false, "toggle" to true)) {
            remote.receive(command(action))
            assertEquals(action, paused, film.paused)
            assertEquals(!paused, core.session.awake)
        }
        assertEquals(Phase.LOADING, core.session.phase)
        core.session.fail(film, Failure.OPEN)
        assertFalse(core.session.run(PhoneCommand.Play))
    }

    @Test
    fun aChoiceReplacesTheFilmLeftBehindWithoutOpeningItFirst() = runTest {
        val core = FakeCore(this)
        val remote = leftBehind(core)
        val film = core.session.presentation!!
        val opened = mutableListOf<String?>()
        core.session.onPresentation = { opened += it?.item?.id }
        remote.receive(play("a", "episode"))
        runCurrent()
        assertEquals("episode", core.session.presentation!!.item.id)
        assertFalse("film" in opened)
        // A choice that is refused leaves it as it was.
        core.session.closeVideo(core.session.presentation!!)
        core.session.present(FakeCore.FILM, 1500.0)
        core.session.show(FakeTransport(1500.0))
        stage.visible = false
        core.session.leave()
        remote.receive(play("b", "gone"))
        runCurrent()
        assertEquals("film", core.session.presentation!!.item.id)
        assertTrue(core.session.presentation!!.paused && core.session.phase == Phase.LOADING)
        assertEquals("film", film.item.id)
        // Forgotten without opening the app.
        core.session.show(FakeTransport(1500.0))
        stage.visible = false
        core.session.leave()
        val before = stage.opened
        remote.receive(command("stop"))
        assertEquals("idle", server.states.last().getString("status"))
        assertEquals(before, stage.opened)
        remote.appeared()
        assertNull(core.session.presentation)
    }

    @Test
    fun aFailureIsOneSentence() = runTest {
        val core = FakeCore(this)
        ready(core)
        core.session.present(FakeCore.FILM)
        core.session.fail(core.session.presentation!!, Failure.TIMEOUT)
        assertEquals("error", server.states.last().getString("status"))
        assertEquals(Failure.TIMEOUT.message, server.states.last().getString("message"))
        assertFalse(core.session.run(PhoneCommand.Play))
    }

    @Test
    fun aCodeOpensTheAppAndLeavesWhenItExpiresIsCancelledOrTheServiceEnds() = runTest {
        val remote = ready(FakeCore(this))
        fun show(id: String) = remote.receive(pairing(id))
        stage.visible = false
        show("a")
        assertEquals(1, stage.opened)
        assertEquals(Pairing("a", "iPhone", "012345", 60), remote.pairing)
        advanceTimeBy(60_001)
        assertNull(remote.pairing)
        assertEquals(listOf("a"), server.cancelled)
        show("b")
        remote.receive("""[{"hide_pairing":{"pairing_id":"a"}}]""")
        assertNotNull("another code", remote.pairing)
        remote.receive("""[{"hide_pairing":{"pairing_id":"b"}}]""")
        assertNull(remote.pairing)
        show("c")
        remote.setOn(false)
        assertNull(remote.pairing)
        show("d")
        assertNull("a late event of a stopped server", remote.pairing)
    }

    @Test
    fun aTunnelIsOfferedOnlyAsAnOverlayAndAMobileNetworkNever() {
        assertTrue(NetworkAddresses.offered("wlan0", false, "192.168.4.5"))
        assertTrue(NetworkAddresses.offered("tun0", true, "100.64.0.1"))
        for (address in listOf("10.8.0.2", "100.63.0.1", "100.128.0.1", "192.168.4.5")) {
            assertFalse(NetworkAddresses.offered("tun0", true, address))
        }
        assertFalse(NetworkAddresses.offered("rmnet_data0", false, "10.20.30.40"))
    }

    @Test
    fun aLongNameIsCutToOneLabelWithoutSplittingALetter() {
        assertEquals("TV", NsdAnnouncer.label("TV"))
        val cut = NsdAnnouncer.label("Спальня 📺".repeat(6))
        assertTrue(cut.encodeToByteArray().size in 60..63)
        assertEquals(cut, cut.encodeToByteArray().decodeToString())
    }
}

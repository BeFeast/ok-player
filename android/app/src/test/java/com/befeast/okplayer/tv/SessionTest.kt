package com.befeast.okplayer.tv

import androidx.compose.runtime.snapshots.Snapshot
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runCurrent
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
    fun aPhoneChoiceFromBeforeSignOutCannotOpenAfterSigningInAgain() = runTest {
        val core = FakeCore(this)
        val session = core.session
        session.pair()
        val release = CompletableDeferred<Unit>()
        core.beforeReply = { if (it.getString("action") == "row") release.await() }
        val choice = launch {
            assertEquals(Session.REPLACED, session.playChosen("film", 0.0) { true })
        }
        advanceUntilIdle()
        assertEquals("row", core.actions.last())
        session.signOut()
        session.pair()
        release.complete(Unit)
        choice.join()
        assertNull(session.presentation)
    }

    @Test
    fun signOutClearsPlaybackBeforeLogoutReturns() = runTest {
        val core = FakeCore(this)
        val session = core.session
        session.pair()
        session.play(FakeCore.FILM)
        val film = session.presentation!!
        assertNotNull(session.stream(film))
        session.attach(FakeTransport(), film)
        session.showing(film)
        val release = CompletableDeferred<Unit>()
        core.beforeReply = { if (it.getString("action") == "logout") release.await() }
        val logout = launch { session.signOut() }
        advanceUntilIdle()
        assertFalse(logout.isCompleted)
        assertNull(session.user)
        assertNull(core.store.grant)
        assertTrue(session.entries.isEmpty())
        assertNull(session.presentation)
        assertNull(session.transport)
        assertFalse(session.awake)
        assertNull(session.stream(film))
        assertEquals(1, core.actions.count { it == "tvstop" })
        release.complete(Unit)
        logout.join()
    }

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
        assertEquals(listOf("visibility", "credential", "folders", "children"), core.actions.takeLast(4))
        assertFalse(core.requests.first { it.getString("action") == "visibility" }.getBoolean("show_adult"))
    }

    @Test
    fun applyingTheLibraryPolicyRequestsHiddenFolderDiscovery() = runTest {
        val core = FakeCore(this)
        core.session.pair()
        val policy = core.requests.single { it.getString("action") == "visibility" }
        assertTrue(policy.optBoolean("check_folders"))
    }

    @Test
    fun theFirstLibraryWaitsForFolderDiscoveryAndOpensWhenTheListArrives() = runTest {
        val core = FakeCore(this)
        var discovery = """{"folders":"loading","hiddenSet":0}"""
        core.replies["folders"] = { Reply.parse(discovery) }
        val signIn = launch { core.session.pair() }
        runCurrent()

        assertEquals(listOf("connect", "visibility", "credential", "folders"), core.actions)
        assertNotNull(core.session.status)
        assertTrue(core.session.entries.isEmpty())
        assertNull(core.session.error)

        discovery = """{"folders":"ready","hiddenSet":1}"""
        advanceTimeBy(250)
        runCurrent()
        signIn.join()
        assertEquals(listOf("folders", "children"), core.actions.takeLast(2))
        assertEquals(listOf(FakeCore.FILM), core.session.entries)
        assertNull(core.session.status)
    }

    private val later = """{"folders":"later","again":2,"hiddenSet":0}"""
    private val ready = """{"folders":"ready","hiddenSet":1}"""

    @Test
    fun endlessBackoffStillOpensTheFilteredLibrary() = runTest {
        val core = FakeCore(backgroundScope)
        core.replies["folders"] = { Reply.parse(later) }
        val signIn = launch { core.session.pair() }
        runCurrent()

        assertTrue(signIn.isCompleted)
        assertEquals(listOf("movies 0"), core.asked())
        assertEquals(listOf(FakeCore.FILM), core.session.entries)
        assertNull(core.session.status)
        advanceTimeBy(1_999)
        runCurrent()
        assertEquals(1, core.actions.count { it == "folders" })
        advanceTimeBy(1)
        runCurrent()
        assertEquals(2, core.actions.count { it == "folders" })
        advanceTimeBy(4_000)
        runCurrent()
        assertEquals(4, core.actions.count { it == "folders" })
        assertEquals(listOf("movies 0"), core.asked())
        assertEquals(listOf(FakeCore.FILM), core.session.entries)
        assertNull(core.session.error)
    }

    @Test
    fun recoveryWithANewHiddenSetReadsTheOpenPageFromTheStartOnce() = runTest {
        val core = FakeCore(backgroundScope)
        val replies = ArrayDeque(listOf(later, """{"folders":"loading","hiddenSet":0}""", ready))
        core.replies["folders"] = { Reply.parse(replies.removeFirst()) }
        var checked = false
        core.replies["children"] = {
            if (checked) Reply(entries = listOf(FakeCore.EPISODE))
            else Reply(entries = listOf(FakeCore.FILM), nextOffset = 36)
        }
        launch { core.session.pair() }
        runCurrent()
        assertEquals(listOf("movies 0"), core.asked())
        core.session.open(core.session.path, 36)

        advanceTimeBy(2_000)
        runCurrent()
        assertEquals(2, core.actions.count { it == "folders" })
        assertEquals(listOf("movies 0", "movies 36"), core.asked())
        checked = true
        advanceTimeBy(250)
        runCurrent()
        advanceTimeBy(10_000)
        runCurrent()

        assertEquals(listOf("movies 0", "movies 36", "movies 0"), core.asked())
        assertEquals(3, core.actions.count { it == "folders" })
        assertEquals(listOf(FakeCore.MOVIES), core.session.path)
        assertEquals(listOf(FakeCore.EPISODE), core.session.entries)
        assertNull(core.session.nextOffset)
        assertNull(core.session.error)
    }

    @Test
    fun recoveryKeepsTheLoadedRowsAndFocusOnTheSameRowOfPageTwo() = runTest {
        val (core, rows) = pagedRecovery(backgroundScope)
        val session = core.session
        session.pair()
        session.open(session.path, 36)
        session.focusedRow = rows[37].id

        advanceTimeBy(2_000)
        runCurrent()

        assertEquals(listOf("movies 0", "movies 36", "movies 0", "movies 36"), core.asked())
        assertEquals(rows, session.entries)
        assertEquals(rows[37].id, session.rereadFocus)
    }

    @Test
    fun recoveryMovesFocusToTheFollowingRowWhenTheFocusedRowIsHidden() = runTest {
        val (core, rows) = pagedRecovery(backgroundScope, hidden = 38)
        val session = core.session
        session.pair()
        session.open(session.path, 36)
        session.focusedRow = rows[37].id

        advanceTimeBy(2_000)
        runCurrent()

        assertEquals(rows[38].id, session.rereadFocus)
        assertEquals(rows - rows[37], session.entries)
    }

    private fun pagedRecovery(scope: CoroutineScope, hidden: Int? = null): Pair<FakeCore, List<Item>> {
        val core = FakeCore(scope)
        val rows = (1..44).map { Item("folder-$it", "Folder $it", "Folder", folder = true) }
        var scans = 0
        core.replies["folders"] = { Reply.parse(if (scans++ == 0) later else ready) }
        core.replies["children"] = { request ->
            val start = request.getInt("offset")
            val page = rows.drop(start).take(36).filterNot { scans > 1 && it.id == "folder-$hidden" }
            Reply(entries = page, nextOffset = if (start == 0) 36 else null)
        }
        return core to rows
    }

    @Test
    fun recoveryWaitsForNavigationAndRefreshesTheNewFolder() = runTest {
        val core = twoLibraries(backgroundScope) { _, _ -> Reply(entries = listOf(FakeCore.EPISODE)) }
        var discovery = later
        core.replies["folders"] = { Reply.parse(discovery) }
        launch { core.session.pair() }
        runCurrent()

        val release = CompletableDeferred<Unit>()
        core.beforeReply = {
            if (it.optString("parent") == shows.id && core.asked().count { it == "shows 0" } == 1) {
                release.await()
            }
        }
        val navigation = launch { core.session.open(listOf(shows)) }
        runCurrent()
        assertFalse(navigation.isCompleted)
        discovery = ready
        advanceTimeBy(2_000)
        runCurrent()
        assertEquals(listOf("movies 0", "shows 0"), core.asked())
        assertNotNull(core.session.status)
        release.complete(Unit)
        runCurrent()
        Snapshot.sendApplyNotifications()
        runCurrent()

        assertEquals(listOf("movies 0", "shows 0", "shows 0"), core.asked())
        assertEquals(listOf(shows), core.session.path)
        assertEquals(listOf(FakeCore.EPISODE), core.session.entries)
        assertNull(core.session.status)
    }

    @Test
    fun theFolderCheckContinuesWhileClosedAndThePageRefreshesOnReturn() = runTest {
        val core = FakeCore(backgroundScope)
        var discovery = later
        core.replies["folders"] = { Reply.parse(discovery) }
        core.session.pair()
        core.session.leave()

        discovery = ready
        core.replies["children"] = { Reply(entries = listOf(FakeCore.EPISODE)) }
        advanceTimeBy(2_000)
        runCurrent()
        assertEquals(2, core.actions.count { it == "folders" })
        assertEquals(listOf(FakeCore.FILM), core.session.entries)

        core.session.comeBack()
        Snapshot.sendApplyNotifications()
        runCurrent()
        assertEquals(listOf(FakeCore.EPISODE), core.session.entries)
    }

    @Test
    fun switchingAccountsCancelsAnInFlightFolderPoll() = runTest {
        val core = FakeCore(backgroundScope)
        var discovery = later
        core.replies["folders"] = { Reply.parse(discovery) }
        launch { core.session.pair() }
        runCurrent()

        val oldPoll = CompletableDeferred<Unit>()
        core.beforeReply = {
            if (it.optString("action") == "folders" && core.actions.count { it == "folders" } == 2) {
                oldPoll.await()
            }
        }
        advanceTimeBy(2_000)
        runCurrent()
        assertEquals(2, core.actions.count { it == "folders" })

        core.replies["connect"] = { Reply(user = "Bea") }
        discovery = ready
        core.session.pair()
        oldPoll.complete(Unit)
        advanceTimeBy(10_000)
        runCurrent()

        assertEquals("Bea", core.session.user)
        assertEquals(3, core.actions.count { it == "folders" })
        assertEquals(listOf("movies 0", "movies 0"), core.asked())
        assertEquals(listOf(FakeCore.FILM), core.session.entries)
    }

    @Test
    fun pollingWaitsForPlaybackAndDoesNotReloadAnUnchangedHiddenSet() = runTest {
        val core = FakeCore(backgroundScope)
        var discovery = later
        core.replies["folders"] = { Reply.parse(discovery) }
        launch { core.session.pair() }
        runCurrent()
        core.session.play(FakeCore.FILM)
        val film = core.session.presentation!!
        assertNotNull(core.session.stream(film))
        core.session.showing(film)

        discovery = """{"folders":"ready","hiddenSet":0}"""
        advanceTimeBy(2_000)
        runCurrent()
        assertSame(film, core.session.presentation)
        assertEquals(1, core.actions.count { it == "folders" })
        assertEquals(listOf("movies 0"), core.asked())

        core.session.closeVideo(film)
        Snapshot.sendApplyNotifications()
        advanceTimeBy(10_000)
        runCurrent()
        assertEquals(2, core.actions.count { it == "folders" })
        assertEquals(listOf("movies 0"), core.asked())
        assertEquals(listOf(FakeCore.FILM), core.session.entries)
    }

    @Test
    fun anUncheckedFolderShowsAnErrorAndCanBeRetried() = runTest {
        val core = FakeCore(backgroundScope)
        var discovery = later
        core.replies["folders"] = { Reply.parse(discovery) }
        val unchecked = "Jellyfin could not list the folders. Try again to load all movies."
        core.replies["children"] = { Reply(error = unchecked) }
        launch { core.session.pair() }
        runCurrent()

        assertEquals(unchecked, core.session.error)
        assertNull(core.session.status)
        discovery = ready
        core.replies["children"] = { Reply(entries = listOf(FakeCore.FILM)) }
        core.session.refresh()
        assertEquals(listOf(FakeCore.FILM), core.session.entries)
        assertNull(core.session.error)
        advanceTimeBy(10_000)
        runCurrent()
        assertEquals(2, core.actions.count { it == "folders" })
    }

    @Test
    fun recoveryClearsAnUncheckedFolderErrorAfterReadingThePage() = runTest {
        val core = FakeCore(backgroundScope)
        var discovery = later
        core.replies["folders"] = { Reply.parse(discovery) }
        core.replies["children"] = { Reply(error = "Jellyfin could not list the folders.") }
        launch { core.session.pair() }
        runCurrent()
        assertNotNull(core.session.error)

        discovery = ready
        core.replies["children"] = { Reply(entries = listOf(FakeCore.FILM)) }
        advanceTimeBy(2_000)
        runCurrent()

        assertEquals(listOf("movies 0", "movies 0"), core.asked())
        assertEquals(listOf(FakeCore.FILM), core.session.entries)
        assertNull(core.session.error)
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

    private val shows = Item("shows", "Shows", "CollectionFolder", true, "tvshows")
    private val series = Item("series", "Space", "Series", true)
    private val denied = Reply(error = "Access denied", accessDenied = true)

    /** Two libraries. `children` answers for what the first one does not. */
    private fun twoLibraries(scope: CoroutineScope, children: (parent: String, offset: Int) -> Reply) =
        FakeCore(scope).apply {
            replies["visibility"] = { Reply(libraries = listOf(FakeCore.MOVIES, shows)) }
            replies["children"] = { request ->
                val parent = request.getString("parent")
                if (parent == "movies") Reply(entries = listOf(FakeCore.FILM), nextOffset = 36)
                else children(parent, request.getInt("offset"))
            }
        }

    private fun FakeCore.asked() = requests.filter { it.getString("action") == "children" }
        .map { "${it.getString("parent")} ${it.getInt("offset")}" }

    @Test
    fun choosingARefusedLibraryTwiceReturnsToTheLastFolderRead() = runTest {
        val core = twoLibraries(this) { parent, _ ->
            if (parent == "shows") Reply(entries = listOf(series))
            else Reply(entries = listOf(FakeCore.EPISODE), nextOffset = 36)
        }
        core.session.pair()
        core.session.open(listOf(shows))
        core.session.open(listOf(shows, series))
        val first = CompletableDeferred<Unit>()
        core.beforeReply = { if (core.asked().count { it == "movies 0" } == 2) first.await() }
        core.replies["children"] = { denied }
        val pending = launch { core.session.open(listOf(FakeCore.MOVIES)) }
        advanceUntilIdle()
        core.session.open(listOf(FakeCore.MOVIES))
        first.complete(Unit)
        pending.join()
        assertEquals(listOf(shows, series), core.session.path)
        assertEquals(listOf(FakeCore.EPISODE), core.session.entries)
        assertEquals(36, core.session.nextOffset)
        assertEquals("Access denied", core.session.error)
    }

    @Test
    fun openingAChildClosedByLoadMoreShowsTheRefusalAndReturnsToTheLibrary() = runTest {
        val season = Item("season", "One", "Season", true)
        val core = twoLibraries(this) { parent, offset ->
            when {
                parent == "shows" -> Reply(entries = listOf(series))
                offset == 36 -> denied.copy(closed = listOf(ClosedFolder("shows", "season")))
                parent == "series" -> Reply(entries = listOf(season), nextOffset = 36)
                else -> Reply(error = "Check the Jellyfin request and try again.")
            }
        }
        core.session.pair()
        core.session.open(listOf(shows))
        core.session.open(listOf(shows, series))
        val more = CompletableDeferred<Unit>()
        val child = CompletableDeferred<Unit>()
        core.beforeReply = {
            when (it.getString("parent")) {
                "series" -> more.await()
                "season" -> child.await()
            }
        }
        val pending = launch { core.session.open(listOf(shows, series), 36) }
        advanceUntilIdle()
        val chosen = launch { core.session.open(core.session.path + core.session.entries.single()) }
        advanceUntilIdle()
        more.complete(Unit)
        pending.join()
        child.complete(Unit)
        chosen.join()
        assertEquals("Access denied", core.session.error)
        assertEquals(listOf(shows), core.session.path)
        assertEquals(listOf(series), core.session.entries)
    }

    @Test
    fun aRefusedLibraryLeavesTheOtherOneOnScreenAndIsAskedForAgain() = runTest {
        var answer = denied
        val core = twoLibraries(this) { _, _ -> answer }
        core.session.pair()
        core.session.open(listOf(shows))
        assertEquals("Access denied", core.session.error)
        assertNull(core.session.status)
        assertEquals(listOf(FakeCore.MOVIES, shows), core.session.libraries)
        assertEquals(listOf(FakeCore.MOVIES), core.session.path)
        assertEquals(listOf(FakeCore.FILM), core.session.entries)
        assertEquals(36, core.session.nextOffset)
        assertEquals(listOf("movies 0", "shows 0"), core.asked())
        answer = Reply(error = "Offline")
        core.session.open(listOf(shows))
        assertEquals("Offline", core.session.error)
        answer = Reply(entries = listOf(series))
        core.session.open(listOf(shows))
        assertNull(core.session.error)
        assertEquals(listOf(shows), core.session.path)
        assertEquals(listOf(series), core.session.entries)
    }

    @Test
    fun aRefusedFolderReturnsToTheOneAboveItWithoutIt() = runTest {
        val core = twoLibraries(this) { parent, _ ->
            if (parent == "shows") Reply(entries = listOf(series, FakeCore.EPISODE)) else denied
        }
        core.session.pair()
        core.session.open(listOf(shows))
        core.session.open(listOf(shows, series))
        assertEquals("Access denied", core.session.error)
        assertEquals(listOf(shows), core.session.path)
        assertEquals(listOf(FakeCore.EPISODE), core.session.entries)
    }

    @Test
    fun aRefusalFurtherDownALibraryClosesItsPage() = runTest {
        val core = twoLibraries(this) { _, offset ->
            if (offset == 0) Reply(entries = listOf(series), nextOffset = 36) else denied
        }
        core.session.pair()
        core.session.open(listOf(shows))
        core.session.open(listOf(shows), 36)
        assertEquals("Access denied", core.session.error)
        assertTrue(core.session.path.isEmpty() && core.session.entries.isEmpty())
        assertNull(core.session.nextOffset)
        assertEquals(2, core.session.libraries.size)
    }

    @Test
    fun aRefusedFolderThatWasOpenReadsTheOneAboveItAgain() = runTest {
        val core = twoLibraries(this) { parent, offset ->
            when {
                parent == "shows" -> Reply(entries = listOf(series))
                offset == 0 -> Reply(entries = listOf(FakeCore.EPISODE), nextOffset = 36)
                else -> denied
            }
        }
        core.session.pair()
        core.session.open(listOf(shows))
        core.session.open(listOf(shows, series))
        core.session.open(listOf(shows, series), 36)
        assertEquals(listOf("movies 0", "shows 0", "series 0", "series 36", "shows 0"), core.asked())
        assertEquals(listOf(shows), core.session.path)
        assertEquals(listOf(series), core.session.entries)
        assertEquals("Access denied", core.session.error)
    }

    @Test
    fun aPageThatWasNotReadIsReadAgainAfterARefusal() = runTest {
        var offline = true
        val core = twoLibraries(this) { parent, _ -> if (parent == "shows") denied else Reply() }
        val children = core.replies.getValue("children")
        core.replies["children"] = { request ->
            if (offline && request.getString("parent") == "movies") Reply(error = "Offline") else children(request)
        }
        core.session.pair()
        assertEquals("Offline", core.session.error)
        offline = false
        core.session.open(listOf(shows))
        assertEquals(listOf("movies 0", "shows 0", "movies 0"), core.asked())
        assertEquals(listOf(FakeCore.MOVIES), core.session.path)
        assertEquals(listOf(FakeCore.FILM), core.session.entries)
        assertEquals("Access denied", core.session.error)
    }

    @Test
    fun whatTheCoreClosedWithAFolderGoesToo() = runTest {
        val core = twoLibraries(this) { parent, _ ->
            if (parent == "shows") Reply(entries = listOf(series))
            else denied.copy(closed = listOf(ClosedFolder("shows", "shows"), ClosedFolder("shows", "series")))
        }
        core.session.pair()
        core.session.open(listOf(shows))
        core.session.open(listOf(shows, series))
        assertTrue(core.session.path.isEmpty() && core.session.entries.isEmpty())
        assertEquals(2, core.session.libraries.size)
        assertEquals(
            listOf(ClosedFolder("a", "b")),
            Reply.parse("""{"error":"x","accessDenied":true,"closed":[{"root":"a","id":"b"}]}""").closed,
        )
    }

    /** Outside the hours of the account nothing is refused, and nobody is signed out. */
    @Test
    fun anAccountThatIsNotLetInNowClosesNothing() = runTest {
        val core = twoLibraries(this) { _, _ -> Reply(error = "Try again later") }
        core.session.pair()
        core.session.open(listOf(shows))
        assertEquals("Try again later", core.session.error)
        assertEquals(listOf(shows), core.session.path)
        assertEquals(2, core.session.libraries.size)
        assertNotNull(core.session.user)
        assertNotNull(core.store.grant)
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
    fun aClosedTitleAfterSleepStopsAtTheFirstRefusal() = runTest {
        val core = FakeCore(this)
        val session = core.session
        session.pair()
        session.present(FakeCore.FILM)
        val film = session.presentation!!
        session.stream(film)
        session.attach(FakeTransport(30.0), film)
        session.showing(film)
        session.leave()
        session.comeBack()
        var asked = 0
        core.replies["tvplay"] = {
            asked++
            Reply.parse("""{"error":"Closed","policyRefusal":true}""")
        }
        assertNull(session.stream(film))
        assertEquals(1, asked)
        assertEquals(Phase.FAILED, session.phase)
        assertEquals(Failure.OPEN, session.failure)
        assertEquals("Closed", session.hostState().message)
        assertEquals(film, session.presentation)
        session.tryAgain(film)
        assertEquals(30.0, session.presentation!!.start, 0.01)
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

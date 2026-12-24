package com.befeast.okplayer.tv

import android.app.Application
import android.system.Os
import java.io.File
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.launch

/** What lives as long as the process: the core, the session and the server for phones. */
class TvApp : Application() {
    val scope = MainScope()
    lateinit var session: Session private set
    lateinit var video: VideoPlayer private set
    lateinit var remote: PhoneRemote private set
    val stage = TvStage(this)

    override fun onCreate() {
        super.onCreate()
        // Rust's default is a folder that apps cannot write.
        Os.setenv("TMPDIR", cacheDir.path, true)
        val client = JellyfinClient()
        session = Session(KeystoreGrants(File(noBackupFilesDir, "jellyfin")), scope, TvFormats(this)::read, client::send)
        video = VideoPlayer(this, session, scope)
        val server = NativeRemoteServer(File(noBackupFilesDir, "remote"), playerName(this), client)
        remote = PhoneRemote(
            session, server, NsdAnnouncer(this), PreferenceSwitch(this), stage, scope,
            { playerName(this) }, NetworkAddresses::current,
        )
        server.onEvents(remote::drain)
        scope.launch { session.start() }
    }
}

package com.befeast.okplayer.tv

import android.content.Context
import androidx.annotation.OptIn
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.Tracks
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.ExoPlayer
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** One Media3 player for each presentation of the session. It follows the session and not the
 * screen, because Compose stops drawing before an app in the background is told to let go. */
class VideoPlayer(private val context: Context, private val session: Session, private val scope: CoroutineScope) {
    var player by mutableStateOf<ExoPlayer?>(null); private set
    private var opening: Job? = null

    init {
        session.onPresentation = { request ->
            release()
            if (request != null) opening = scope.launch { open(request) }
        }
    }

    private fun release() {
        opening?.cancel()
        opening = null
        val old = player ?: return
        // First, because Media3 reports a decoder that is slow to go from inside `release`, and
        // the word of a player that is gone must not count.
        player = null
        old.release()
    }

    @OptIn(UnstableApi::class)
    private suspend fun open(request: Presentation) {
        val url = session.stream(request) ?: return
        val player = ExoPlayer.Builder(context)
            .setAudioAttributes(
                AudioAttributes.Builder().setUsage(C.USAGE_MEDIA)
                    .setContentType(C.AUDIO_CONTENT_TYPE_MOVIE).build(), true,
            )
            .setHandleAudioBecomingNoisy(true)
            .setSeekBackIncrementMs(10_000).setSeekForwardIncrementMs(30_000)
            .build()
        this.player = player
        // A phone may already move or pause a video that is still opening.
        val transport = PlayerTransport(player)
        player.addListener(object : Player.Listener {
            override fun onRenderedFirstFrame() = session.showing(request)
            override fun onEvents(player: Player, events: Player.Events) = session.playbackChanged()
            override fun onPlayerError(error: PlaybackException) = failed(request, player, Failure.STREAM)
            // Media3 leaves out a track it cannot play and goes on without a picture or a sound.
            override fun onTracksChanged(tracks: Tracks) {
                if (tracks.leftOut(C.TRACK_TYPE_VIDEO) || tracks.leftOut(C.TRACK_TYPE_AUDIO)) {
                    failed(request, player, Failure.STREAM)
                }
            }
            override fun onPlaybackStateChanged(state: Int) {
                if (state == Player.STATE_ENDED && this@VideoPlayer.player === player) session.closeVideo(request)
            }
        })
        // This place wins over the one in the manifest, so the stream is opened there once.
        player.setMediaItem(
            MediaItem.Builder().setUri(url).setMimeType(MimeTypes.APPLICATION_M3U8).build(),
            (request.start * 1000).toLong(),
        )
        player.playWhenReady = !request.paused
        player.prepare()
        session.attach(transport, request)
        var waited = 0
        // An encoder can take long. A copied film that shows nothing will not.
        while (waited < if (request.copied && session.phase == Phase.LOADING) COPY_SECONDS else TIMEOUT_SECONDS) {
            delay(1_000)
            val waiting = session.phase == Phase.LOADING || player.playbackState == Player.STATE_BUFFERING
            waited = if (waiting) waited + 1 else 0
        }
        failed(request, player, Failure.TIMEOUT)
    }

    @OptIn(UnstableApi::class)
    private fun Tracks.leftOut(type: Int) = containsType(type) && !isTypeSelected(type)

    private fun failed(request: Presentation, player: ExoPlayer, why: Failure) {
        if (this.player !== player || session.presentation !== request) return
        // Where it was, or where it was going.
        val position = player.currentPosition.coerceAtLeast(0) / 1000.0
        request.paused = !player.playWhenReady
        val again = session.encodeInstead(request, position)
        if (!again) session.fail(request, why, position)
        release()
        if (again) opening = scope.launch { open(request) }
    }

    private class PlayerTransport(private val player: ExoPlayer) : Transport {
        // Already the target while Media3 seeks.
        override val position get() = player.currentPosition.coerceAtLeast(0) / 1000.0
        override val duration get() = player.duration.takeIf { it != C.TIME_UNSET && it > 0 }?.let { it / 1000.0 }
        override val paused get() = !player.playWhenReady
        override fun pause(on: Boolean) {
            player.playWhenReady = !on
        }
        override fun seek(seconds: Double) = player.seekTo((seconds * 1000).toLong())
    }

    private companion object {
        const val TIMEOUT_SECONDS = 45
        const val COPY_SECONDS = 20
    }
}

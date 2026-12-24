package com.befeast.okplayer.tv

import android.content.Context
import android.hardware.display.DisplayManager
import android.media.MediaCodecInfo.CodecProfileLevel as Level
import android.view.Display
import android.view.Display.HdrCapabilities
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.ExoPlaybackException
import androidx.media3.exoplayer.RendererCapabilities
import androidx.media3.exoplayer.audio.DefaultAudioSink
import androidx.media3.exoplayer.audio.MediaCodecAudioRenderer
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.exoplayer.mediacodec.MediaCodecUtil
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** One video decoder as Android describes it. `levels` holds its profiles and levels, and
 * `rate` the pictures a second at its largest size. */
data class VideoDecoder(
    val mime: String,
    val hardware: Boolean,
    val levels: List<Pair<Int, Int>>,
    val width: Int,
    val height: Int,
    val rate: Double,
    val bitrate: Int,
)

/** What the core needs to choose between a copy of the film and an encoded one:
 * `jellyfin::tv_format::Tv`. `channels` is by the core's name of the codec. */
fun describeTv(decoders: List<VideoDecoder>, channels: Map<String, Int>, screen: Set<Int>): JSONObject {
    /** The best decoder for any of the profiles, with a hardware one first. */
    fun best(mime: String, names: List<Int>, step: Int, vararg profiles: Int): JSONObject? {
        val able = decoders.filter { it.mime == mime }.mapNotNull { decoder ->
            decoder.levels.filter { it.first in profiles }.maxOfOrNull { it.second }?.let { decoder to it }
        }
        val (decoder, level) = able.maxWithOrNull(
            compareBy({ it.first.hardware }, { it.first.width.toLong() * it.first.height }, { it.second }),
        ) ?: return null
        // A box's processor claims every size and keeps up with a small picture only.
        val width = if (decoder.hardware) decoder.width else minOf(decoder.width, 1280)
        val height = if (decoder.hardware) decoder.height else minOf(decoder.height, 720)
        val rate = if (decoder.hardware) decoder.rate else minOf(decoder.rate, 30.0)
        // Android's levels are single bits in the order of the standard.
        val name = names[(level.countTrailingZeroBits() / step).coerceAtMost(names.lastIndex)]
        return JSONObject().put("level", name).put("width", width).put("height", height)
            .put("bitrate", decoder.bitrate).put("pixels", width * height * rate)
    }
    val ten = intArrayOf(Level.HEVCProfileMain10, Level.HEVCProfileMain10HDR10, Level.HEVCProfileMain10HDR10Plus)
    return JSONObject()
        .put("h264", best(MimeTypes.VIDEO_H264, H264_LEVELS, 1, Level.AVCProfileHigh))
        .put("hevc", best(MimeTypes.VIDEO_H265, HEVC_LEVELS, 2, Level.HEVCProfileMain, *ten))
        .put("hevc10", best(MimeTypes.VIDEO_H265, HEVC_LEVELS, 2, *ten))
        .put("hdr10", HdrCapabilities.HDR_TYPE_HDR10 in screen)
        .put("hlg", HdrCapabilities.HDR_TYPE_HLG in screen)
        .apply { channels.forEach { (codec, most) -> put(codec, most) } }
}

/** Jellyfin's names. The second one is level 1b. */
private val H264_LEVELS = listOf(10, 10, 11, 12, 13, 20, 21, 22, 30, 31, 32, 40, 41, 42, 50, 51, 52, 60, 61, 62)

/** Each has a bit for the main tier and one for the high tier. */
private val HEVC_LEVELS = listOf(30, 60, 63, 90, 93, 120, 123, 150, 153, 156, 180, 183, 186)

/** Asks this TV, its screen and what plays its sound. Any of them but the decoders can change
 * while the app runs. */
@OptIn(UnstableApi::class)
class TvFormats(private val context: Context) {
    private var decoders: List<VideoDecoder>? = null

    suspend fun read(): JSONObject {
        val video = decoders ?: withContext(Dispatchers.Default) {
            listOf(MimeTypes.VIDEO_H264, MimeTypes.VIDEO_H265).flatMap(::decoders)
        }.also { decoders = it }
        return describeTv(video, channels(), screen())
    }

    private fun decoders(mime: String): List<VideoDecoder> = try {
        MediaCodecUtil.getDecoderInfos(mime, false, false).mapNotNull { info ->
            val able = info.capabilities?.videoCapabilities ?: return@mapNotNull null
            val (width, height) = SIZES.find { able.isSizeSupported(it.first, it.second) } ?: return@mapNotNull null
            VideoDecoder(
                mime, info.hardwareAccelerated, info.profileLevels.map { it.profile to it.level }, width, height,
                able.getSupportedFrameRatesFor(width, height).upper, able.bitrateRange.upper,
            )
        }
    } catch (_: MediaCodecUtil.DecoderQueryException) {
        emptyList()
    }

    /** The player's own rule: a decoder on the TV, or what is behind HDMI takes it as it is. */
    private fun channels(): Map<String, Int> {
        val sink = DefaultAudioSink.Builder(context).build()
        val renderer = MediaCodecAudioRenderer(context, MediaCodecSelector.DEFAULT, null, null, sink)
        fun plays(mime: String, channels: Int) = try {
            val format = Format.Builder().setSampleMimeType(mime).setChannelCount(channels).setSampleRate(48_000)
            RendererCapabilities.getFormatSupport(renderer.supportsFormat(format.build())) == C.FORMAT_HANDLED
        } catch (_: ExoPlaybackException) {
            false
        }
        val found = AUDIO.mapValues { (_, mime) -> listOf(8, 6, 2).find { plays(mime, it) } ?: 0 }
        sink.release()
        return found
    }

    /** What the user has not switched off in Settings. */
    @Suppress("DEPRECATION") // Its successor needs Android 14.
    private fun screen(): Set<Int> =
        context.getSystemService(DisplayManager::class.java)?.getDisplay(Display.DEFAULT_DISPLAY)
            ?.hdrCapabilities?.supportedHdrTypes?.toSet().orEmpty()

    private companion object {
        val SIZES = listOf(4096 to 2304, 4096 to 2160, 3840 to 2160, 2560 to 1440, 1920 to 1088, 1920 to 1080, 1280 to 720)
        val AUDIO = mapOf(
            "aac" to MimeTypes.AUDIO_AAC, "ac3" to MimeTypes.AUDIO_AC3, "eac3" to MimeTypes.AUDIO_E_AC3,
        )
    }
}

package com.befeast.okplayer.tv

import android.media.MediaCodecInfo.CodecProfileLevel as Level
import android.view.Display.HdrCapabilities
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TvFormatsTest {
    private fun h264(hardware: Boolean, width: Int = 1920, height: Int = 1088, level: Int = Level.AVCLevel42) =
        VideoDecoder("video/avc", hardware, listOf(Level.AVCProfileHigh to level), width, height, 60.0, 60_000_000)

    private fun hevc(vararg levels: Pair<Int, Int>, hardware: Boolean = true) =
        VideoDecoder("video/hevc", hardware, levels.toList(), 3840, 2160, 60.0, 100_000_000)

    private fun tv(vararg decoders: VideoDecoder) = describeTv(decoders.toList(), emptyMap(), emptySet())

    private fun JSONObject.level(codec: String) = optJSONObject(codec)?.getInt("level")

    @Test
    fun androidsLevelsBecomeJellyfins() {
        for ((level, name) in listOf(
            Level.AVCLevel1 to 10, Level.AVCLevel31 to 31, Level.AVCLevel41 to 41, Level.AVCLevel52 to 52,
            Level.AVCLevel62 to 62,
        )) assertEquals(name, tv(h264(true, level = level)).level("h264"))
        for ((level, name) in listOf(
            Level.HEVCMainTierLevel1 to 30, Level.HEVCHighTierLevel4 to 120, Level.HEVCMainTierLevel51 to 153,
            Level.HEVCHighTierLevel51 to 153, Level.HEVCMainTierLevel62 to 186,
        )) assertEquals(name, tv(hevc(Level.HEVCProfileMain to level)).level("hevc"))
    }

    @Test
    fun tenBitsNeedADecoderForThem() {
        val eight = tv(hevc(Level.HEVCProfileMain to Level.HEVCMainTierLevel51))
        assertTrue(eight.has("hevc"))
        assertFalse(eight.has("hevc10"))
        val ten = tv(
            hevc(Level.HEVCProfileMain to Level.HEVCMainTierLevel51, Level.HEVCProfileMain10HDR10 to Level.HEVCMainTierLevel5),
        )
        assertEquals(listOf(153, 150), listOf(ten.level("hevc"), ten.level("hevc10")))
        assertFalse(tv(h264(true).copy(levels = listOf(Level.AVCProfileMain to Level.AVCLevel52))).has("h264"))
    }

    @Test
    fun theHardwareDecoderCountsAndAProcessorOnlyForASmallPicture() {
        val software = h264(false, 4096, 2304, Level.AVCLevel52)
        val both = tv(software, h264(true)).getJSONObject("h264")
        assertEquals(1920, both.getInt("width"))
        assertEquals(1920.0 * 1088 * 60, both.getDouble("pixels"), 1.0)
        assertEquals(60_000_000, both.getInt("bitrate"))
        val alone = tv(software).getJSONObject("h264")
        assertEquals(listOf(1280, 720), listOf(alone.getInt("width"), alone.getInt("height")))
        assertEquals(1280.0 * 720 * 30, alone.getDouble("pixels"), 1.0)
    }

    @Test
    fun theScreenAndTheSoundAreNamedAsTheCoreReadsThem() {
        val tv = describeTv(emptyList(), mapOf("aac" to 8, "ac3" to 6, "eac3" to 0), setOf(HdrCapabilities.HDR_TYPE_HLG))
        assertEquals(listOf(8, 6, 0), listOf("aac", "ac3", "eac3").map(tv::getInt))
        assertEquals(listOf(false, true), listOf("hdr10", "hlg").map(tv::getBoolean))
        val hdr10 = describeTv(emptyList(), emptyMap(), setOf(HdrCapabilities.HDR_TYPE_HDR10))
        assertEquals(listOf(true, false), listOf("hdr10", "hlg").map(hdr10::getBoolean))
    }
}

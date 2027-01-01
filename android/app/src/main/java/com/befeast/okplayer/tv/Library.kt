package com.befeast.okplayer.tv

import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/** `optString` turns a JSON null into the word "null". */
internal fun JSONObject.text(key: String): String? = if (isNull(key)) null else optString(key)
internal fun JSONObject.number(key: String): Int? = if (isNull(key)) null else optInt(key)
internal fun JSONArray.objects(): List<JSONObject> = (0 until length()).mapNotNull(::optJSONObject)

data class Video(
    val id: String,
    val series: String? = null,
    val season: Int? = null,
    val episode: Int? = null,
    val year: Int? = null,
) {
    val episodeLabel: String?
        get() = series?.let { if (season != null && episode != null) "$it · S$season E$episode" else it }
}

data class Item(
    val id: String,
    val title: String,
    val kind: String,
    val folder: Boolean,
    val collection: String? = null,
    val video: Video? = null,
)

/** A folder as one library lists it. */
data class ClosedFolder(val root: String, val id: String)

/** The core's answer to one Jellyfin action. */
data class Reply(
    val error: String? = null,
    val expired: Boolean = false,
    val accessDenied: Boolean = false,
    val policyRefusal: Boolean = false,
    /** What the core has closed with the folder that the server refused. */
    val closed: List<ClosedFolder> = emptyList(),
    val code: String? = null,
    val user: String? = null,
    val libraries: List<Item>? = null,
    val folders: String? = null,
    val hiddenSet: Long? = null,
    val again: Int? = null,
    val entries: List<Item>? = null,
    val nextOffset: Int? = null,
    val server: String? = null,
    val credential: String? = null,
    val stream: String? = null,
    /** The server is asked for the film's own picture, not for an encoded one. */
    val copied: Boolean = false,
    /** Library rows of the `row` action. */
    val rows: List<Item>? = null,
) {
    companion object {
        val unreadable = Reply(error = "Could not read the server response.")

        fun parse(text: String): Reply = try {
            val json = JSONObject(text)
            Reply(
                error = json.text("error"),
                expired = json.optBoolean("expired"),
                accessDenied = json.optBoolean("accessDenied"),
                policyRefusal = json.optBoolean("policyRefusal"),
                closed = json.optJSONArray("closed")?.objects().orEmpty()
                    .map { ClosedFolder(it.getString("root"), it.getString("id")) },
                code = json.text("code"),
                user = json.text("user"),
                libraries = json.optJSONArray("libraries")?.objects()?.map(::item),
                folders = json.text("folders"),
                hiddenSet = if (json.isNull("hiddenSet")) null else json.getLong("hiddenSet"),
                again = json.number("again"),
                entries = json.optJSONArray("entries")?.objects()?.map(::item),
                nextOffset = json.number("nextOffset"),
                server = json.text("server"),
                credential = json.text("credential"),
                stream = json.text("stream"),
                copied = json.optBoolean("copied"),
                rows = json.optJSONArray("items")?.objects()?.map(::row),
            )
        } catch (_: JSONException) {
            unreadable
        }

        private fun item(json: JSONObject) = Item(
            json.getString("id"), json.getString("title"), json.getString("kind"),
            json.getBoolean("folder"), json.text("collection"), json.optJSONObject("video")?.let(::video),
        )

        private fun row(json: JSONObject) = Item(
            json.getString("id"), json.getString("title"), json.getString("kind"), false, null, video(json),
        )

        private fun video(json: JSONObject) = Video(
            json.getString("id"), json.text("series"), json.number("season"), json.number("episode"),
            json.number("year"),
        )
    }
}

/** The saved sign-in. The credential is the core's own document and a bearer secret. */
data class Grant(val server: String, val credential: String)

interface GrantStore {
    /** Null without a sign-in. Throws when there is one that cannot be read. */
    fun load(): Grant?
    fun save(grant: Grant?)
}

/** The player only receives the core's loopback manifest, never a server address. */
internal fun loopbackManifest(value: String?): String? =
    value?.takeIf { Regex("http://127\\.0\\.0\\.1:[0-9]{1,5}/[A-Za-z0-9/._-]*master\\.m3u8").matches(it) }

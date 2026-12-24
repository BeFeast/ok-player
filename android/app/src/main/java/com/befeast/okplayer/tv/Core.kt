package com.befeast.okplayer.tv

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/** The core's Jellyfin client. One request at a time, never on the main thread. */
class JellyfinClient {
    internal val handle = Native.jellyfinNew()

    @OptIn(ExperimentalCoroutinesApi::class)
    private val worker = Dispatchers.IO.limitedParallelism(1)

    suspend fun send(request: JSONObject): Reply = withContext(worker) {
        Native.jellyfinRequest(handle, request.toString().encodeToByteArray())
            ?.let { Reply.parse(it.decodeToString()) } ?: Reply.unreadable
    }
}

/** The shared server, for the life of the process. */
class NativeRemoteServer(directory: File, name: String, client: JellyfinClient) : RemoteServer {
    private val handle = Native.remoteNew(
        JSONObject()
            .put("directory", directory.path)
            .put("name", name)
            .put("platform", "androidtv")
            .put("version", BuildConfig.VERSION_NAME)
            .put("features", JSONObject().put("youtube", false).put("volume", false).put("fullscreen", false))
            .bytes(),
    )

    init {
        Native.remoteSetJellyfin(handle, client.handle)
    }

    fun onEvents(drain: () -> Unit) {
        val main = Handler(Looper.getMainLooper())
        Native.onWake = { main.post(drain) }
    }

    override fun start() = Native.remoteStart(handle)?.decodeToString()
    override fun stop() = Native.remoteStop(handle)

    override fun service(): RemoteServer.Service? {
        val json = document(Native.remoteStatus(handle)) ?: return null
        val port = json.number("port") ?: return null
        val service = json.optJSONObject("service") ?: return null
        val addresses = json.getJSONArray("addresses")
        val txt = service.getJSONArray("txt")
        return RemoteServer.Service(
            port, List(addresses.length()) { "${addresses.getString(it)}:$port" }, service.getString("type"),
            List(txt.length()) { txt.getString(it) }.associate { it.substringBefore('=') to it.substringAfter('=') },
        )
    }

    override fun publish(state: String) {
        Native.remotePublish(handle, state.encodeToByteArray())
    }

    override fun setPresence(name: String, addresses: List<String>) {
        Native.remoteSetPresence(
            handle, JSONObject().put("name", name).put("addresses", JSONArray(addresses)).bytes(),
        )
    }

    override fun cancelPairing(id: String) = Native.remoteCancelPairing(handle, id.encodeToByteArray())

    override fun phones(): List<Phone> = try {
        JSONArray(Native.remotePhones(handle)?.decodeToString() ?: "[]").objects()
            .map { Phone(it.getString("id"), it.getString("name")) }
    } catch (_: JSONException) {
        emptyList()
    }

    override fun removePhone(id: String) =
        Native.remoteRemovePhone(handle, id.encodeToByteArray())?.decodeToString()

    override fun drain() = PhoneEvent.parse(Native.remoteDrain(handle)?.decodeToString() ?: "[]")

    private fun JSONObject.bytes() = toString().encodeToByteArray()
    private fun document(bytes: ByteArray?) = try {
        bytes?.let { JSONObject(it.decodeToString()) }
    } catch (_: JSONException) {
        null
    }
}

/** Announces the server's port through Android's own DNS-SD. The multicast lock lets the
 * phones' questions through Wi-Fi while the server runs. */
class NsdAnnouncer(context: Context) : Announcer {
    private val nsd = context.getSystemService(NsdManager::class.java)
    private val lock = context.getSystemService(WifiManager::class.java)
        ?.createMulticastLock("OKPlayer.PhoneRemote")?.apply { setReferenceCounted(false) }
    private val main = Handler(Looper.getMainLooper())
    private var listener: NsdManager.RegistrationListener? = null

    override fun announce(name: String, service: RemoteServer.Service, onName: (String?) -> Unit) {
        val info = NsdServiceInfo().apply {
            serviceName = label(name)
            serviceType = service.type
            port = service.port
            service.txt.forEach { (key, value) -> setAttribute(key, value) }
        }
        val mine = object : NsdManager.RegistrationListener {
            private fun tell(name: String?) {
                main.post { if (listener === this) onName(name) }
            }
            // Another player can have the name already. Android then picks a new one.
            override fun onServiceRegistered(info: NsdServiceInfo) = tell(info.serviceName)
            override fun onRegistrationFailed(info: NsdServiceInfo, error: Int) = tell(null)
            override fun onServiceUnregistered(info: NsdServiceInfo) = Unit
            override fun onUnregistrationFailed(info: NsdServiceInfo, error: Int) = Unit
        }
        listener = mine
        lock?.acquire()
        nsd?.registerService(info, NsdManager.PROTOCOL_DNS_SD, mine)
    }

    override fun withdraw() {
        val mine = listener ?: return
        listener = null
        // Android throws for a registration that already failed.
        runCatching { nsd?.unregisterService(mine) }
        lock?.release()
    }

    companion object {
        /** A DNS-SD instance name is one DNS label of 63 bytes. Never splits a letter. */
        fun label(name: String): String {
            var end = name.length
            while (name.substring(0, end).encodeToByteArray().size > 63) {
                end = name.offsetByCodePoints(end, -1)
            }
            return name.substring(0, end)
        }
    }
}

/** The sign-in, encrypted with a key that never leaves the Android Keystore. */
class KeystoreGrants(private val file: File) : GrantStore {
    private val keys = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    override fun load(): Grant? {
        if (!file.exists()) return null
        val sealed = file.readBytes()
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, sealed, 0, IV_BYTES))
        val json = JSONObject(cipher.doFinal(sealed, IV_BYTES, sealed.size - IV_BYTES).decodeToString())
        return Grant(json.getString("server"), json.getString("credential"))
    }

    override fun save(grant: Grant?) {
        if (grant == null) {
            check(file.delete() || !file.exists())
            keys.deleteEntry(ALIAS)
            return
        }
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.ENCRYPT_MODE, key())
        val json = JSONObject().put("server", grant.server).put("credential", grant.credential)
        val sealed = cipher.iv + cipher.doFinal(json.toString().encodeToByteArray())
        check(cipher.iv.size == IV_BYTES)
        val next = File(file.path + ".new")
        next.writeBytes(sealed)
        check(next.renameTo(file))
    }

    private fun key(): SecretKey = (keys.getKey(ALIAS, null) as SecretKey?) ?: KeyGenerator
        .getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").apply {
            init(
                KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256).build(),
            )
        }.generateKey()

    private companion object {
        const val ALIAS = "jellyfin"
        const val CIPHER = "AES/GCM/NoPadding"
        const val IV_BYTES = 12
    }
}

class PreferenceSwitch(context: Context) : SwitchStore {
    private val store = context.getSharedPreferences("phone_remote", Context.MODE_PRIVATE)
    override var enabled: Boolean
        get() = store.getBoolean("enabled", false)
        set(value) = store.edit().putBoolean("enabled", value).apply()
}

/** The name the user gave the TV, and the app's. Android 14 does not announce a service whose
 * name another one on the TV has, whatever its type, and the TV's own services use its name. */
fun playerName(context: Context): String {
    val device = Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)?.trim()
    return "${device?.takeIf(String::isNotEmpty) ?: android.os.Build.MODEL} (OK Player)"
}

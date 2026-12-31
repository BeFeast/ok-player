package com.befeast.okplayer.tv

/** The C ABI of the shared core (`okp-ffi`) through `cpp/bridge.c`. Text is UTF-8 bytes.
 * Never log a document: they can hold a credential, a pairing code or a media address. */
internal object Native {
    /** Called on a server thread. It may only schedule a drain. */
    @Volatile
    var onWake: () -> Unit = {}

    init {
        System.loadLibrary("okplayer")
    }

    @JvmStatic
    fun wake() = onWake()

    @JvmStatic external fun jellyfinNew(): Long
    @JvmStatic external fun jellyfinAhead(client: Long, request: ByteArray): ByteArray?
    @JvmStatic external fun jellyfinRequest(client: Long, request: ByteArray): ByteArray?
    @JvmStatic external fun remoteNew(config: ByteArray): Long
    @JvmStatic external fun remoteStart(remote: Long): ByteArray?
    @JvmStatic external fun remoteStop(remote: Long)
    @JvmStatic external fun remoteStatus(remote: Long): ByteArray?
    @JvmStatic external fun remotePublish(remote: Long, state: ByteArray): Boolean
    @JvmStatic external fun remoteSetPresence(remote: Long, presence: ByteArray): Boolean
    @JvmStatic external fun remoteSetJellyfin(remote: Long, client: Long)
    @JvmStatic external fun remoteCancelPairing(remote: Long, pairing: ByteArray)
    @JvmStatic external fun remotePhones(remote: Long): ByteArray?
    @JvmStatic external fun remoteRemovePhone(remote: Long, phone: ByteArray): ByteArray?
    @JvmStatic external fun remoteDrain(remote: Long): ByteArray?
}

package com.befeast.okplayer.tv

import java.net.Inet4Address
import java.net.NetworkInterface
import java.net.SocketException

/** The IPv4 addresses a phone could reach this TV at. The core keeps only private and
 * overlay ranges of them. */
object NetworkAddresses {
    fun current(): List<String> = try {
        NetworkInterface.getNetworkInterfaces()?.toList().orEmpty()
            .filter { it.isUp && !it.isLoopback }
            .flatMap { link ->
                link.inetAddresses.toList().filterIsInstance<Inet4Address>()
                    .mapNotNull(Inet4Address::getHostAddress)
                    .filter { offered(link.name, link.isPointToPoint, it) }
            }.distinct()
    } catch (_: SocketException) {
        emptyList()
    }

    /** A tunnel counts only when it is an overlay network (100.64/10); behind any other VPN
     * is somebody's office. A mobile operator's network has no phone of this home behind it. */
    fun offered(link: String, tunnel: Boolean, address: String): Boolean {
        if (listOf("rmnet", "ccmni", "p2p").any(link::startsWith)) return false
        if (!tunnel) return true
        val parts = address.split('.').mapNotNull(String::toIntOrNull)
        return parts.size == 4 && parts[0] == 100 && parts[1] in 64..127
    }
}

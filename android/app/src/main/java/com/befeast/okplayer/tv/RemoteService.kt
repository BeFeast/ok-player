package com.befeast.okplayer.tv

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.provider.Settings

/** Keeps the process and the server for phones alive while the app is closed. */
class RemoteService : Service() {
    private val remote get() = (application as TvApp).remote

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // Android can bring a killed service back after the switch went off, or without letting
        // it into the foreground. The app starts it again the next time it is opened.
        if (!show() || !remote.enabled) {
            stopSelf()
            return START_NOT_STICKY
        }
        remote.setServing(true)
        return START_STICKY
    }

    override fun onDestroy() {
        remote.setServing(false)
        super.onDestroy()
    }

    /** False when Android refuses. */
    private fun show(): Boolean {
        getSystemService(NotificationManager::class.java)
            .createNotificationChannel(NotificationChannel(CHANNEL, "Phone remote", NotificationManager.IMPORTANCE_LOW))
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        val note = Notification.Builder(this, CHANNEL).setSmallIcon(R.drawable.ic_remote)
            .setContentTitle("Phone remote is on").setContentIntent(open).setOngoing(true).build()
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(1, note, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
            } else {
                startForeground(1, note)
            }
        } catch (_: IllegalStateException) { // ForegroundServiceStartNotAllowedException, from Android 12
            return false
        }
        return true
    }

    private companion object {
        const val CHANNEL = "phone_remote"
    }
}

/** Brings the service back after a boot and after an update, if the switch was on. */
class RestartReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED && intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        (context.applicationContext as TvApp).remote.resume()
    }
}

class TvStage(private val context: Context) : Stage {
    override var visible = false

    /** The exemption from Android's block on background starts that a user can give.
     * Android 9 has no such block. */
    override val canOpen
        get() = Build.VERSION.SDK_INT < Build.VERSION_CODES.Q || Settings.canDrawOverlays(context)

    override fun open() = context.startActivity(
        Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
    )

    /** Called only where Android allows it: on screen, after a boot and after an update. */
    override fun startService() {
        context.startForegroundService(Intent(context, RemoteService::class.java))
    }

    override fun stopService() {
        context.stopService(Intent(context, RemoteService::class.java))
    }
}

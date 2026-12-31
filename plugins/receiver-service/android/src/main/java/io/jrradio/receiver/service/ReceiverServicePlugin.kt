package io.jrradio.receiver.service

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin

// Called from Rust when reception starts and stops.
@TauriPlugin
class ReceiverServicePlugin(private val activity: Activity) : Plugin(activity) {
    @Command
    fun start(invoke: Invoke) {
        try {
            if (Build.VERSION.SDK_INT >= 33 &&
                ContextCompat.checkSelfPermission(activity, Manifest.permission.POST_NOTIFICATIONS) !=
                PackageManager.PERMISSION_GRANTED
            ) {
                // Reception continues without it; only the notification is hidden.
                activity.runOnUiThread {
                    ActivityCompat.requestPermissions(
                        activity,
                        arrayOf(Manifest.permission.POST_NOTIFICATIONS),
                        REQUEST_NOTIFICATIONS,
                    )
                }
            }
            ContextCompat.startForegroundService(activity, Intent(activity, ReceiverService::class.java))
            invoke.resolve()
        } catch (e: Exception) {
            invoke.reject(e.message ?: "バックグラウンド受信を開始できません")
        }
    }

    @Command
    fun stop(invoke: Invoke) {
        activity.stopService(Intent(activity, ReceiverService::class.java))
        invoke.resolve()
    }

    private companion object {
        const val REQUEST_NOTIFICATIONS = 7301
    }
}

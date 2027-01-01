package io.jrradio.receiver.service

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import androidx.activity.result.ActivityResult
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin

@InvokeArg
class DriverArgs {
    var arguments: String = ""
}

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

    // SDR Driver (marto.rtl_tcp_andro) serves one rtl_tcp client per start:
    // it opens the dongle, waits for one connection and closes when that
    // client leaves. So it is started before every reception, and the result
    // tells when its server is ready (or why it failed).
    @Command
    fun openDriver(invoke: Invoke) {
        val args = invoke.parseArgs(DriverArgs::class.java)
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse("iqsrc://" + args.arguments))
        try {
            startActivityForResult(invoke, intent, "driverResult")
        } catch (e: ActivityNotFoundException) {
            invoke.reject("SDR Driver（marto.rtl_tcp_andro）がインストールされていません。")
        }
    }

    @ActivityCallback
    fun driverResult(invoke: Invoke, result: ActivityResult) {
        if (result.resultCode == Activity.RESULT_OK) {
            invoke.resolve()
            return
        }
        val data = result.data
        val reason = when (data?.getIntExtra("marto.rtl_tcp_andro.RtlTcpExceptionId", -1) ?: -1) {
            0 -> "USB の使用が許可されませんでした。"
            2 -> "RTL-SDR が見つかりません。USB で接続されているか確認してください。"
            4 -> "RTL-SDR を挿し直してください。"
            5 -> "SDR Driver はほかのアプリで使用中です。"
            else -> "SDR Driver を開始できませんでした。"
        }
        val detail = data?.getStringExtra("detailed_exception_message")
        invoke.reject(if (detail.isNullOrBlank()) reason else "$reason（$detail）")
    }

    private companion object {
        const val REQUEST_NOTIFICATIONS = 7301
    }
}

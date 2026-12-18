package com.rikka.fairy.service

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat
import com.rikka.fairy.MainActivity
import com.rikka.fairy.R
import com.rikka.fairy.data.ConnectionState
import com.rikka.fairy.data.FairyApi
import com.rikka.fairy.data.Prefs
import com.rikka.fairy.data.SseEvent
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import okhttp3.Call
import org.json.JSONObject

object FairyEventBus {
    private val _events = MutableSharedFlow<SseEvent>(extraBufferCapacity = 256)
    val events: SharedFlow<SseEvent> = _events

    private val _connection = MutableStateFlow(ConnectionState.DISCONNECTED)
    val connection: StateFlow<ConnectionState> = _connection

    @Volatile
    var isAppForeground: Boolean = false

    suspend fun emitEvent(event: SseEvent) {
        // Backpressure the socket reader instead of dropping the terminal event.
        _events.emit(event)
    }

    fun setConnection(state: ConnectionState) {
        _connection.value = state
    }
}

class FairySyncService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val api = FairyApi()
    private var loopJob: Job? = null
    private var currentCall: Call? = null
    private var nextNotifyId = 2001

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        ensureChannels()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_RECONNECT -> {
                startForeground(FOREGROUND_ID, buildStatusNotification("正在连接 Fairy…"))
                restartLoop()
                return START_STICKY
            }
            else -> {
                startForeground(FOREGROUND_ID, buildStatusNotification("Fairy 实时连接中"))
                if (loopJob?.isActive != true) {
                    restartLoop()
                }
                return START_STICKY
            }
        }
    }

    private fun restartLoop() {
        currentCall?.cancel()
        loopJob?.cancel()
        loopJob = scope.launch {
            var backoffMs = 1500L
            while (isActive) {
                val settings = Prefs(applicationContext).load()
                if (settings.serverUrl.isBlank() || settings.token.isBlank()) {
                    FairyEventBus.setConnection(ConnectionState.DISCONNECTED)
                    updateForegroundNotification("等待配置 Fairy 服务器")
                    delay(4000)
                    continue
                }

                FairyEventBus.setConnection(ConnectionState.CONNECTING)
                try {
                    val call = api.sseClient.newCall(api.buildSseRequest(settings))
                    currentCall = call
                    call.execute().use { resp ->
                        if (resp.code == 401) {
                            FairyEventBus.setConnection(ConnectionState.UNAUTHORIZED)
                            updateForegroundNotification("配对 Token 无效，请检查设置")
                            delay(8000)
                            return@use
                        }
                        if (!resp.isSuccessful) {
                            FairyEventBus.setConnection(ConnectionState.ERROR)
                            delay(backoffMs)
                            backoffMs = (backoffMs * 2).coerceAtMost(20_000L)
                            return@use
                        }

                        backoffMs = 1500L
                        FairyEventBus.setConnection(ConnectionState.CONNECTED)
                        updateForegroundNotification("已连接到 Fairy")

                        val source = resp.body?.source() ?: return@use
                        var currentEvent = "message"
                        val dataBuilder = StringBuilder()

                        while (isActive) {
                            val line = source.readUtf8Line() ?: break
                            when {
                                line.isEmpty() -> {
                                    if (dataBuilder.isNotEmpty()) {
                                        val payload = dataBuilder.toString().trimEnd('\n')
                                        val ev = SseEvent(currentEvent, payload)
                                        FairyEventBus.emitEvent(ev)
                                        if (!FairyEventBus.isAppForeground) {
                                            when (currentEvent) {
                                                "push" -> postPushNotification(payload)
                                                "mobile_delivery" -> postDeliveryNotification(payload)
                                            }
                                        }
                                        dataBuilder.clear()
                                        currentEvent = "message"
                                    }
                                }
                                line.startsWith(":") -> {
                                    // Heartbeat comment (: ping)
                                }
                                line.startsWith("event:") -> {
                                    currentEvent = line.removePrefix("event:").trim()
                                }
                                line.startsWith("data:") -> {
                                    dataBuilder.append(line.removePrefix("data:").trimStart()).append('\n')
                                }
                            }
                        }
                    }
                } catch (_: Throwable) {
                    if (isActive) {
                        FairyEventBus.setConnection(ConnectionState.ERROR)
                        updateForegroundNotification("连接中断，正在重连…")
                        delay(backoffMs)
                        backoffMs = (backoffMs * 2).coerceAtMost(20_000L)
                    }
                }
            }
        }
    }

    private fun postPushNotification(payload: String) {
        val obj = runCatching { JSONObject(payload) }.getOrNull() ?: return
        val title = obj.optString("title", "Fairy")
        val text = obj.optString("text", "").trim()
        if (text.isEmpty()) return

        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pi = PendingIntent.getActivity(
            this,
            0,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val notif = NotificationCompat.Builder(this, CHANNEL_MESSAGES)
            .setSmallIcon(R.drawable.ic_launcher_fairy)
            .setContentTitle(title)
            .setContentText(text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(text))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setAutoCancel(true)
            .setContentIntent(pi)
            .build()

        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.notify(nextNotifyId++, notif)
    }

    private fun postDeliveryNotification(payload: String) {
        val delivery = runCatching { JSONObject(payload).optJSONObject("delivery") }.getOrNull() ?: return
        val id = delivery.optString("id", "")
        val name = delivery.optString("name", "file").ifBlank { "file" }
        val kind = delivery.optString("kind", "file")
        val caption = delivery.optString("caption", "").trim()
        val title = if (kind == "image") "Fairy 发来一张图片" else "Fairy 发来一个文件"
        val text = if (caption.isBlank()) name else "$name · $caption"

        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            putExtra("fairy_delivery_id", id)
            putExtra("fairy_delivery_target", delivery.optString("target", "main"))
        }
        val pi = PendingIntent.getActivity(
            this,
            id.hashCode(),
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )

        val notif = NotificationCompat.Builder(this, CHANNEL_MESSAGES)
            .setSmallIcon(R.drawable.ic_launcher_fairy)
            .setContentTitle(title)
            .setContentText(text)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setAutoCancel(true)
            .setContentIntent(pi)
            .build()

        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val notifyId = 3000 + (id.hashCode() and 0x0fffffff)
        nm.notify(notifyId, notif)
    }

    private fun buildStatusNotification(text: String): Notification {
        val openIntent = Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        }
        val pi = PendingIntent.getActivity(
            this,
            1,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        return NotificationCompat.Builder(this, CHANNEL_SERVICE)
            .setSmallIcon(R.drawable.ic_launcher_fairy)
            .setContentTitle("Fairy")
            .setContentText(text)
            .setOngoing(true)
            .setSilent(true)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setContentIntent(pi)
            .build()
    }

    private fun updateForegroundNotification(text: String) {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.notify(FOREGROUND_ID, buildStatusNotification(text))
    }

    private fun ensureChannels() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            val serviceChannel = NotificationChannel(
                CHANNEL_SERVICE,
                "Fairy 后台连接",
                NotificationManager.IMPORTANCE_LOW
            ).apply {
                description = "保持与桌面端 Fairy 的实时连接"
                setShowBadge(false)
            }
            val msgChannel = NotificationChannel(
                CHANNEL_MESSAGES,
                "Fairy 消息通知",
                NotificationManager.IMPORTANCE_HIGH
            ).apply {
                description = "接收 Fairy 主动发来的提醒与回复"
            }
            nm.createNotificationChannel(serviceChannel)
            nm.createNotificationChannel(msgChannel)
        }
    }

    override fun onDestroy() {
        currentCall?.cancel()
        scope.cancel()
        FairyEventBus.setConnection(ConnectionState.DISCONNECTED)
        super.onDestroy()
    }

    companion object {
        private const val CHANNEL_SERVICE = "fairy_sync_service"
        private const val CHANNEL_MESSAGES = "fairy_messages"
        private const val FOREGROUND_ID = 1001
        const val ACTION_START = "com.rikka.fairy.START"
        const val ACTION_RECONNECT = "com.rikka.fairy.RECONNECT"
        const val ACTION_STOP = "com.rikka.fairy.STOP"

        fun start(context: Context, reconnect: Boolean = false) {
            val intent = Intent(context, FairySyncService::class.java).apply {
                action = if (reconnect) ACTION_RECONNECT else ACTION_START
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun stop(context: Context) {
            val intent = Intent(context, FairySyncService::class.java).apply {
                action = ACTION_STOP
            }
            context.startService(intent)
        }
    }
}

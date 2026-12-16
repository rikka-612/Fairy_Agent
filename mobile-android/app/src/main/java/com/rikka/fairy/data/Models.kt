package com.rikka.fairy.data

sealed class ChatTarget {
    data object Fairy : ChatTarget()
    data class Short(val id: String, val title: String = "New conversation") : ChatTarget()
}

data class ReplyRef(
    val id: String,
    val role: String,
    val text: String
)

data class FairyMessage(
    val id: String,
    val role: String, // "user" | "fairy"
    val text: String,
    val atMs: Long,
    val reaction: String? = null,
    val replyTo: ReplyRef? = null,
    val voice: Boolean = false,
    val isPending: Boolean = false,
    val animateOnAppear: Boolean = false
)

data class FairyStatus(
    val running: Boolean = false,
    val lastMessageId: String = "",
    val lastMessageAtMs: Long = 0L
)

data class FairyPage(
    val messages: List<FairyMessage>,
    val hasMore: Boolean
)

data class ShortSummary(
    val id: String,
    val title: String,
    val app: String,
    val turnCount: Int,
    val isAgent: Boolean,
    val byFairy: Boolean,
    val updatedAt: Long
)

data class ShortTurn(
    val question: String,
    val answer: String,
    val model: String,
    val startedMs: Long? = null,
    val screen: Boolean = false,
    val messages: List<TaskMessage> = emptyList()
)

data class TaskMessage(
    val id: String,
    val role: String, // "agent" | "user"
    val text: String,
    val stepCount: Int = 0
)

data class TaskStep(
    val id: String,
    val kind: String,
    val text: String,
    val stepType: String? = null,
    val detail: String? = null,
    val ok: Boolean? = null,
    val durMs: Long? = null
)

data class ActiveShortTask(
    val id: String,
    val convId: String,
    val question: String,
    val state: String, // "running" | "needsApproval" | "done" | "failed" | "stopped"
    val answer: String,
    val statusHint: String?,
    val error: String?,
    val summary: String? = null,
    val messages: List<TaskMessage> = emptyList(),
    val queued: List<String> = emptyList(),
    val steps: List<TaskStep> = emptyList(),
    val startedMs: Long = 0L,
    val endedMs: Long? = null
) {
    val isActive: Boolean
        get() = state == "running" || state == "needsApproval"
}

data class MobileDelivery(
    val id: String,
    val name: String,
    val size: Long,
    val mime: String,
    val kind: String,
    val caption: String? = null,
    val target: String = "main",
    val createdMs: Long = 0L,
    val url: String? = null,
    val saved: Boolean = false,
    val localPath: String? = null, // disposable download cache
    val savedLocation: String? = null // MediaStore content URI or pre-Q absolute path
) {
    fun mergeRemote(remote: MobileDelivery): MobileDelivery =
        remote.copy(saved = saved, localPath = localPath, savedLocation = savedLocation)

    fun readableLocation(available: (String) -> Boolean): String? =
        savedLocation?.takeIf(available) ?: localPath?.takeIf(available)
}

data class ShortDetail(
    val id: String,
    val title: String,
    val turns: List<ShortTurn>,
    val isAgent: Boolean,
    val byFairy: Boolean,
    val updatedAt: Long,
    val activeTask: ActiveShortTask? = null
)

data class ModelOption(
    val slug: String,
    val displayName: String,
    val efforts: List<String> = emptyList()
)

data class ModelState(
    val mode: String = "",
    val models: List<ModelOption> = emptyList(),
    val model: String = "",
    val effort: String = "",
    val efforts: List<String> = emptyList()
) {
    val displayName: String
        get() = models.firstOrNull { it.slug == model }?.displayName?.ifBlank { model }
            ?: model.ifBlank { "Model" }
}

data class StreamingState(
    val active: Boolean = false,
    val text: String = "",
    val reasoning: String = "",
    val statusHint: String? = null,
    val error: String? = null
)

data class AttachedFile(
    val id: String,
    val name: String,
    val path: String,
    val size: Long
)

data class AppSettings(
    val serverUrl: String = "http://100.82.60.92:18731",
    val token: String = "",
    val voiceAutoSend: Boolean = true,
    val backgroundSync: Boolean = true,
    val showFairyTasks: Boolean = false,
    val themeMode: String = "light", // "light" | "zzz"
    val fontScale: Float = 1.0f // 0.85f .. 1.25f
)

data class SseEvent(
    val event: String,
    val data: String
)

enum class ConnectionState {
    DISCONNECTED,
    CONNECTING,
    CONNECTED,
    UNAUTHORIZED,
    ERROR
}

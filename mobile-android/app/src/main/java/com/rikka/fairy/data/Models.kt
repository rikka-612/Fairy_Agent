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
    val isPending: Boolean = false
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
    val screen: Boolean = false
)

data class ActiveShortTask(
    val id: String,
    val convId: String,
    val question: String,
    val state: String, // "running" | "needsApproval" | "done" | "failed" | "stopped"
    val answer: String,
    val statusHint: String?,
    val error: String?
) {
    val isActive: Boolean
        get() = state == "running" || state == "needsApproval"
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

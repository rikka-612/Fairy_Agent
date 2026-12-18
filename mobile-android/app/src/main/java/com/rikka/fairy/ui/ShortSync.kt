package com.rikka.fairy.ui

import com.rikka.fairy.data.ActiveShortTask
import com.rikka.fairy.data.AppSettings
import com.rikka.fairy.data.ShortUnavailableException
import com.rikka.fairy.data.UnauthorizedException
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.withTimeoutOrNull
import com.rikka.fairy.data.ChatTarget
import com.rikka.fairy.data.ShortDetail
import com.rikka.fairy.data.StreamingState

internal val ChatUiState.shortId: String?
    get() = (target as? ChatTarget.Short)?.id

internal fun ChatUiState.clearShortActivity() = copy(
    liveTask = null, pendingShortQuestion = null,
    streamingShortId = null, shortStream = StreamingState()
)

// Desktop saves the Turn before retiring its task. During this interval a
// snapshot can contain both. startedMs belongs to the server on both sides.
private fun ShortDetail?.containsTurn(task: ActiveShortTask) =
    this?.id == task.convId && task.startedMs > 0 && turns.any { it.startedMs == task.startedMs }

internal fun ChatUiState.applyShortTask(task: ActiveShortTask): ChatUiState {
    if (shortId != task.convId || activeShort.containsTurn(task)) return this
    val current = liveTask
    if (current != null && current.startedMs > task.startedMs && task.startedMs > 0) return this
    val idle = clearShortActivity()
    return when {
        task.isActive -> idle.copy(liveTask = task)
        task.state == "done" && task.answer.isNotBlank() -> idle.copy(
            // Display the completed result even if the final GET is offline.
            pendingShortQuestion = task.question,
            streamingShortId = task.convId,
            shortStream = StreamingState(text = task.answer)
        )
        task.state == "failed" || task.state == "stopped" -> idle.copy(liveTask = task)
        else -> idle
    }
}

internal fun ChatUiState.applyShortDetail(
    detail: ShortDetail, accepting: Boolean = false
): ChatUiState {
    if (shortId != detail.id) return this
    val previous = activeShort?.takeIf { it.id == detail.id }
    if (previous != null && detail.turns.size < previous.turns.size) return this
    val next = copy(target = ChatTarget.Short(detail.id, detail.title), activeShort = detail)
    val task = detail.activeTask?.takeIf { it.convId == detail.id && !detail.containsTurn(it) }
    if (task != null) return next.clearShortActivity().applyShortTask(task)
    // POST acknowledges before the new task is registered. Only protect the
    // optimistic question during that gap, never a previously observed task.
    if (accepting && pendingShortQuestion != null && shortStream.active &&
        detail.turns.size == (previous?.turns?.size ?: 0)) return next
    return next.clearShortActivity()
}

internal val ChatUiState.shortBusy: Boolean
    get() = liveTask?.isActive == true || shortStream.active

internal val ActiveShortTask.terminalLabel: String?
    get() = when {
        isActive -> null
        state == "failed" -> "已失败"
        state == "stopped" -> "已停止"
        else -> "已完成"
    }

// Confined to the main thread. Only one snapshot request at a time. Events
// arriving during a fetch queue one refresh, and wake a sleeping poller.
internal class ShortSync(
    private val ui: MutableStateFlow<ChatUiState>,
    private val fetch: suspend (AppSettings, String) -> Result<ShortDetail>,
    private val accepting: () -> Boolean,
    private val onTurnsChanged: () -> Unit
) {
    private val wake = Channel<Unit>(Channel.CONFLATED)
    private var revision = 0L
    var foreground = false
        private set

    fun onVisibility(visible: Boolean) {
        foreground = visible
        // MainActivity calls refreshAll on every resume.
        if (!visible) invalidate()
    }

    fun refresh() { wake.trySend(Unit) }
    fun invalidate() { revision++ }

    suspend fun run() {
        var waitMs: Long? = null
        while (true) {
            val wait = waitMs
            if (wait == null) wake.receive()
            else withTimeoutOrNull(wait) { wake.receive() }
            waitMs = poll()
        }
    }

    // Return the next fallback delay, or sleep until an event. A transient
    // error needs a retry even if a done event already stopped the animation.
    internal suspend fun poll(): Long? {
        val state = ui.value
        val id = state.shortId ?: return null
        if (!foreground || state.settings.token.isBlank()) return null
        val version = revision
        val result = fetch(state.settings, id)
        if (!foreground || version != revision || ui.value.shortId != id) return null
        val detail = result.getOrElse { error ->
            if (error is UnauthorizedException || error is ShortUnavailableException) {
                ui.update { it.clearShortActivity().copy(toast = error.message) }
                if (error is ShortUnavailableException) onTurnsChanged()
                return null
            }
            return 3_000L
        }
        val previous = ui.value.activeShort
        val pending = accepting()
        ui.update { it.applyShortDetail(detail, pending) }
        if (previous != null && previous.turns.size != detail.turns.size) onTurnsChanged()
        return if (ui.value.shortBusy) 1_500L else null
    }
}

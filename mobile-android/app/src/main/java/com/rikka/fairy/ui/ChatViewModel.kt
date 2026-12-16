package com.rikka.fairy.ui

import android.app.Application
import android.content.ActivityNotFoundException
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.provider.OpenableColumns
import android.util.Base64
import androidx.core.content.FileProvider
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.rikka.fairy.data.ActiveShortTask
import com.rikka.fairy.data.AppSettings
import com.rikka.fairy.data.AttachedFile
import com.rikka.fairy.data.ChatTarget
import com.rikka.fairy.data.ConnectionState
import com.rikka.fairy.data.DeliveryStore
import com.rikka.fairy.data.FairyApi
import com.rikka.fairy.data.FairyMessage
import com.rikka.fairy.data.MobileDelivery
import com.rikka.fairy.data.ModelState
import com.rikka.fairy.data.Prefs
import com.rikka.fairy.data.ShortDetail
import com.rikka.fairy.data.ShortSummary
import com.rikka.fairy.data.StreamingState
import com.rikka.fairy.data.UnauthorizedException
import com.rikka.fairy.data.VoiceRecorder
import com.rikka.fairy.service.FairyEventBus
import com.rikka.fairy.service.FairySyncService
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File

data class AttachedImage(
    val id: String,
    val dataUrl: String,
    val preview: Bitmap
)

data class ChatUiState(
    val settings: AppSettings = AppSettings(),
    val connection: ConnectionState = ConnectionState.DISCONNECTED,
    val target: ChatTarget = ChatTarget.Fairy,
    val fairyMessages: List<FairyMessage> = emptyList(),
    val fairyHasMore: Boolean = false,
    val isLoadingOlder: Boolean = false,
    val shorts: List<ShortSummary> = emptyList(),
    val activeShort: ShortDetail? = null,
    val deliveries: List<MobileDelivery> = emptyList(),
    val liveTask: ActiveShortTask? = null,
    val pendingShortQuestion: String? = null,
    val fairyStream: StreamingState = StreamingState(),
    val shortStream: StreamingState = StreamingState(),
    val streamingShortId: String? = null,
    val fairyModelState: ModelState = ModelState(),
    val shortModelState: ModelState = ModelState(),
    val isSavingModel: Boolean = false,
    val inputText: String = "",
    val replyingTo: FairyMessage? = null,
    val inChatSearchQuery: String = "",
    val inChatSearchOpen: Boolean = false,
    val drawerSearchQuery: String = "",
    val attachedImages: List<AttachedImage> = emptyList(),
    val attachedFiles: List<AttachedFile> = emptyList(),
    val isUploadingFile: Boolean = false,
    val isRecording: Boolean = false,
    val isTranscribing: Boolean = false,
    val voiceReady: Boolean = true,
    val showSettings: Boolean = false,
    val scrollToBottomTick: Int = 0,
    val toast: String? = null
) {
    val activeStream: StreamingState
        get() = when (target) {
            is ChatTarget.Fairy -> fairyStream
            is ChatTarget.Short -> when {
                streamingShortId == target.id && (shortStream.active || shortStream.text.isNotEmpty()) -> shortStream
                liveTask?.convId == target.id && liveTask.isActive -> StreamingState(active = true)
                else -> StreamingState()
            }
        }

    val activeModelState: ModelState
        get() = when (target) {
            is ChatTarget.Fairy -> fairyModelState
            is ChatTarget.Short -> shortModelState
        }
}

class ChatViewModel(application: Application) : AndroidViewModel(application) {
    private val prefs = Prefs(application)
    private val api = FairyApi()
    private val recorder = VoiceRecorder()
    private var shortPollJob: Job? = null
    private var fgSseJob: Job? = null
    private var fgSseCall: okhttp3.Call? = null
    private val fairyDeltaLock = Any()
    private val pendingFairyDelta = StringBuilder()
    private var fairyDeltaJob: Job? = null
    private var fairyReplyPollJob: Job? = null
    private var fairyReplyAwaiting = false
    private var fairyAwaitingSinceMs = 0L
    private var fairyInitialized = false
    private var fairyAnimateClearJob: Job? = null
    private val deliveryPreviewJobs = mutableSetOf<String>()

    val voiceAmplitude: StateFlow<Float> = recorder.amplitude

    private val _ui = MutableStateFlow(ChatUiState(settings = prefs.load()))
    val ui: StateFlow<ChatUiState> = _ui.asStateFlow()

    init {
        val initial = prefs.load()
        _ui.update { it.copy(settings = initial, showSettings = initial.token.isBlank(), deliveries = DeliveryStore.load(getApplication())) }

        viewModelScope.launch {
            FairyEventBus.connection.collect { state ->
                _ui.update { it.copy(connection = state) }
                if (state == ConnectionState.CONNECTED) {
                    refreshAll(silent = true)
                }
            }
        }

        viewModelScope.launch {
            FairyEventBus.events.collect { ev ->
                handleSseEvent(ev.event, ev.data)
            }
        }

        if (initial.token.isNotBlank()) {
            startSyncIfNeeded(initial)
            ensureForegroundSse(initial)
            refreshAll(silent = true)
        }
    }

    /**
     * Always maintains a live foreground SSE connection inside the ViewModel when the app is open,
     * so streaming never breaks even if Android OEM kills the background service or user disables
     * Background notifications.
     */
    private fun ensureForegroundSse(settings: AppSettings) {
        fgSseCall?.cancel()
        fgSseJob?.cancel()
        if (settings.serverUrl.isBlank() || settings.token.isBlank()) return
        fgSseJob = viewModelScope.launch(Dispatchers.IO) {
            var backoff = 1500L
            while (isActive) {
                // If FairySyncService is already connected, don't duplicate SSE; just watch it.
                if (FairyEventBus.connection.value == ConnectionState.CONNECTED) {
                    delay(3000)
                    continue
                }
                try {
                    val call = api.sseClient.newCall(api.buildSseRequest(settings))
                    fgSseCall = call
                    call.execute().use { resp ->
                        if (!resp.isSuccessful) {
                            delay(backoff)
                            backoff = (backoff * 2).coerceAtMost(12_000L)
                            return@use
                        }
                        backoff = 1500L
                        val source = resp.body?.source() ?: return@use
                        var currentEvent = "message"
                        val dataBuilder = StringBuilder()
                        while (isActive) {
                            val line = source.readUtf8Line() ?: break
                            when {
                                line.isEmpty() -> {
                                    if (dataBuilder.isNotEmpty()) {
                                        val payload = dataBuilder.toString().trimEnd('\n')
                                        // Only emit if service didn't already take over
                                        if (FairyEventBus.connection.value != ConnectionState.CONNECTED) {
                                            FairyEventBus.emitEvent(com.rikka.fairy.data.SseEvent(currentEvent, payload))
                                        }
                                        dataBuilder.clear()
                                        currentEvent = "message"
                                    }
                                }
                                line.startsWith(":") -> {}
                                line.startsWith("event:") -> currentEvent = line.removePrefix("event:").trim()
                                line.startsWith("data:") -> dataBuilder.append(line.removePrefix("data:").trimStart()).append('\n')
                            }
                        }
                    }
                } catch (_: Throwable) {
                    if (isActive) {
                        delay(backoff)
                        backoff = (backoff * 2).coerceAtMost(12_000L)
                    }
                }
            }
        }
    }

    private fun startSyncIfNeeded(settings: AppSettings, reconnect: Boolean = false) {
        if (settings.token.isNotBlank() && settings.backgroundSync) {
            FairySyncService.start(getApplication(), reconnect = reconnect)
        } else if (!settings.backgroundSync) {
            FairySyncService.stop(getApplication())
        }
    }

    fun updateSettings(newSettings: AppSettings) {
        prefs.save(newSettings)
        _ui.update { it.copy(settings = newSettings) }
        startSyncIfNeeded(newSettings, reconnect = true)
        ensureForegroundSse(newSettings)
        refreshAll(silent = false)
    }

    fun updatePreferencesInstant(transform: (AppSettings) -> AppSettings) {
        val prev = _ui.value.settings
        val next = transform(prev)
        prefs.save(next)
        _ui.update { it.copy(settings = next) }
        if (prev.backgroundSync != next.backgroundSync) {
            startSyncIfNeeded(next, reconnect = false)
        }
    }

    fun setShowSettings(show: Boolean) {
        _ui.update { it.copy(showSettings = show) }
    }

    fun updateInput(text: String) {
        _ui.update { it.copy(inputText = text) }
    }

    fun setReplyingTo(msg: FairyMessage?) {
        _ui.update { it.copy(replyingTo = msg) }
    }

    fun showToast(msg: String) {
        _ui.update { it.copy(toast = msg) }
    }

    fun setInChatSearchOpen(open: Boolean) {
        _ui.update {
            it.copy(
                inChatSearchOpen = open,
                inChatSearchQuery = if (!open) "" else it.inChatSearchQuery
            )
        }
    }

    fun updateInChatSearchQuery(q: String) {
        _ui.update { it.copy(inChatSearchQuery = q) }
    }

    fun updateDrawerSearchQuery(q: String) {
        _ui.update { it.copy(drawerSearchQuery = q) }
    }

    fun clearToast() {
        _ui.update { it.copy(toast = null) }
    }

    suspend fun testConnection(candidate: AppSettings): Result<String> {
        val health = api.healthCheck(candidate)
        if (health.isFailure) return health
        val auth = api.testAuth(candidate)
        if (auth.isFailure) return Result.failure(auth.exceptionOrNull()!!)
        return health
    }

    fun refreshAll(silent: Boolean = false) {
        val settings = _ui.value.settings
        if (settings.token.isBlank()) return
        viewModelScope.launch {
            api.bootstrap(settings, limit = 40).onSuccess { data ->
                val settled = data.fairyPage.messages.lastOrNull()?.role == "fairy"
                if (settled) clearPendingFairyDelta()
                val animate = fairyInitialized
                var needAnim = false
                _ui.update { state ->
                    // Preserve any already-loaded older messages when refreshing latest tail
                    val mergedFairy = mergeLatestFairyAnimated(state.fairyMessages, data.fairyPage.messages, animate)
                    needAnim = mergedFairy.any { it.animateOnAppear }
                    state.copy(
                        fairyMessages = mergedFairy,
                        fairyStream = if (settled && state.fairyStream.text.isEmpty()) StreamingState() else state.fairyStream,
                        fairyHasMore = if (state.fairyMessages.size > data.fairyPage.messages.size) {
                            state.fairyHasMore
                        } else {
                            data.fairyPage.hasMore
                        },
                        shorts = data.shorts,
                        fairyModelState = data.fairyModel ?: state.fairyModelState,
                        shortModelState = data.shortModel ?: state.shortModelState,
                        voiceReady = data.voiceReady,
                        deliveries = mergeDeliveryLists(state.deliveries, data.deliveries)
                    )
                }
                fairyInitialized = true
                if (needAnim) scheduleClearFairyAnimationFlags()
                if (settled && isFairyReplySettled(_ui.value.fairyMessages)) clearFairyAwaiting()
                val mergedDeliveries = _ui.value.deliveries
                DeliveryStore.save(getApplication(), mergedDeliveries)
                ensureImagePreviews(mergedDeliveries)
                val target = _ui.value.target
                if (target is ChatTarget.Short) {
                    loadShortDetail(target.id)
                }
                refreshModelCatalog(short = target is ChatTarget.Short)
            }.onFailure { err ->
                _ui.update {
                    it.copy(
                        toast = if (!silent) (err.message ?: "Connection failed") else it.toast,
                        connection = if (err is UnauthorizedException) ConnectionState.UNAUTHORIZED else it.connection
                    )
                }
            }
        }
    }

    fun loadOlderFairyMessages() {
        val state = _ui.value
        if (state.isLoadingOlder || !state.fairyHasMore || state.settings.token.isBlank()) return
        val oldestId = state.fairyMessages.firstOrNull { !it.isPending }?.id ?: return
        _ui.update { it.copy(isLoadingOlder = true) }
        viewModelScope.launch {
            api.fetchFairyMessages(state.settings, limit = 40, before = oldestId).onSuccess { page ->
                _ui.update { cur ->
                    val existingIds = cur.fairyMessages.mapTo(HashSet()) { it.id }
                    val prepended = page.messages.filterNot { it.id in existingIds }
                    cur.copy(
                        fairyMessages = prepended + cur.fairyMessages,
                        fairyHasMore = page.hasMore && prepended.isNotEmpty(),
                        isLoadingOlder = false
                    )
                }
            }.onFailure {
                _ui.update { it.copy(isLoadingOlder = false) }
            }
        }
    }

    fun refreshModelCatalog(short: Boolean) {
        val settings = _ui.value.settings
        if (settings.token.isBlank()) return
        viewModelScope.launch {
            api.fetchModelState(settings, short = short, fetch = true).onSuccess { ms ->
                _ui.update {
                    if (short) it.copy(shortModelState = ms) else it.copy(fairyModelState = ms)
                }
            }
        }
    }

    fun selectModel(model: String, effort: String?) {
        val settings = _ui.value.settings
        if (settings.token.isBlank() || _ui.value.isSavingModel) return
        val isShort = _ui.value.target is ChatTarget.Short
        _ui.update { it.copy(isSavingModel = true) }
        viewModelScope.launch {
            api.setModel(settings, model = model, effort = effort, short = isShort)
                .onSuccess { ms ->
                    _ui.update {
                        if (isShort) {
                            it.copy(shortModelState = ms, isSavingModel = false)
                        } else {
                            it.copy(fairyModelState = ms, isSavingModel = false)
                        }
                    }
                }
                .onFailure { err ->
                    _ui.update {
                        it.copy(
                            isSavingModel = false,
                            toast = err.message ?: "Failed to switch model"
                        )
                    }
                }
        }
    }

    fun selectFairy() {
        _ui.update {
            it.copy(
                target = ChatTarget.Fairy,
                liveTask = null,
                inChatSearchOpen = false,
                inChatSearchQuery = ""
            )
        }
        val settings = _ui.value.settings
        if (settings.token.isNotBlank()) {
            viewModelScope.launch {
                api.fetchFairyMessages(settings, limit = 40).onSuccess { page ->
                    _ui.update { cur ->
                        val merged = mergeLatestFairy(cur.fairyMessages, page.messages)
                        cur.copy(
                            fairyMessages = merged,
                            fairyHasMore = if (cur.fairyMessages.size > page.messages.size) cur.fairyHasMore else page.hasMore
                        )
                    }
                    fairyInitialized = true
                    if (isFairyReplySettled(_ui.value.fairyMessages)) clearFairyAwaiting()
                }
            }
            refreshModelCatalog(short = false)
        }
    }

    fun selectShort(summary: ShortSummary) {
        _ui.update {
            it.copy(
                target = ChatTarget.Short(summary.id, summary.title),
                liveTask = null,
                pendingShortQuestion = null,
                inChatSearchOpen = false,
                inChatSearchQuery = ""
            )
        }
        loadShortDetail(summary.id)
        refreshModelCatalog(short = true)
    }

    fun createNewShort() {
        val settings = _ui.value.settings
        if (settings.token.isBlank()) {
            _ui.update { it.copy(showSettings = true, toast = "Configure server first") }
            return
        }
        viewModelScope.launch {
            api.createShort(settings).onSuccess { detail ->
                _ui.update {
                    it.copy(
                        target = ChatTarget.Short(detail.id, detail.title),
                        activeShort = detail,
                        liveTask = null,
                        pendingShortQuestion = null,
                        shortStream = StreamingState(),
                        streamingShortId = null,
                        inChatSearchOpen = false,
                        inChatSearchQuery = ""
                    )
                }
                refreshShortList()
                refreshModelCatalog(short = true)
            }.onFailure { err ->
                _ui.update { it.copy(toast = err.message ?: "Failed to create conversation") }
            }
        }
    }

    fun deleteShort(convId: String) {
        val settings = _ui.value.settings
        viewModelScope.launch {
            api.deleteShort(settings, convId).onSuccess {
                _ui.update { state ->
                    val nextList = state.shorts.filterNot { it.id == convId }
                    val resetTarget = if (state.target is ChatTarget.Short && state.target.id == convId) {
                        ChatTarget.Fairy
                    } else state.target
                    state.copy(
                        shorts = nextList,
                        target = resetTarget,
                        activeShort = if (state.activeShort?.id == convId) null else state.activeShort,
                        liveTask = if (state.liveTask?.convId == convId) null else state.liveTask
                    )
                }
            }.onFailure { err ->
                _ui.update { it.copy(toast = err.message ?: "Delete failed") }
            }
        }
    }

    private fun loadShortDetail(convId: String, clearStreamIfTurnsGrewFrom: Int? = null) {
        val settings = _ui.value.settings
        viewModelScope.launch {
            api.fetchShortDetail(settings, convId).onSuccess { detail ->
                _ui.update { state ->
                    val updatedTarget = if (state.target is ChatTarget.Short && state.target.id == convId) {
                        ChatTarget.Short(detail.id, detail.title)
                    } else state.target
                    val task = detail.activeTask
                    if (task != null && task.isActive) {
                        // A Codex / Agent task is actively running in this short conversation:
                        // keep user's question and show live task progress!
                        state.copy(
                            activeShort = detail,
                            target = updatedTarget,
                            streamingShortId = convId,
                            liveTask = task,
                            pendingShortQuestion = null,
                            shortStream = StreamingState(active = true)
                        )
                    } else if (task != null) {
                        // A stopped / failed task is kept visible with its messages and steps.
                        state.copy(
                            activeShort = detail,
                            target = updatedTarget,
                            liveTask = task,
                            pendingShortQuestion = null,
                            shortStream = StreamingState()
                        )
                    } else {
                        val turnsGrew = clearStreamIfTurnsGrewFrom != null && detail.turns.size > clearStreamIfTurnsGrewFrom
                        val shouldClear = turnsGrew || (!state.shortStream.active && state.streamingShortId == convId)
                        state.copy(
                            activeShort = detail,
                            target = updatedTarget,
                            liveTask = null,
                            shortStream = if (shouldClear) StreamingState() else state.shortStream,
                            pendingShortQuestion = if (shouldClear) null else state.pendingShortQuestion
                        )
                    }
                }
            }
        }
    }

    private fun startShortSyncFallback(convId: String, previousTurns: Int) {
        shortPollJob?.cancel()
        shortPollJob = viewModelScope.launch {
            // Safety-net polling for both quick LLM turns and longer Codex/Agent tasks
            repeat(120) {
                delay(1500)
                val cur = _ui.value
                if (cur.target !is ChatTarget.Short || cur.target.id != convId) return@launch
                if (!cur.shortStream.active && cur.pendingShortQuestion == null) return@launch
                api.fetchShortDetail(cur.settings, convId).onSuccess { detail ->
                    val task = detail.activeTask
                    if (task != null && task.isActive) {
                        _ui.update { st ->
                            st.copy(
                                activeShort = detail,
                                streamingShortId = convId,
                                liveTask = task,
                                pendingShortQuestion = null,
                                shortStream = StreamingState(active = true)
                            )
                        }
                    } else if (detail.turns.size > previousTurns) {
                        _ui.update { st ->
                            st.copy(
                                activeShort = detail,
                                target = ChatTarget.Short(detail.id, detail.title),
                                liveTask = null,
                                shortStream = StreamingState(),
                                pendingShortQuestion = null
                            )
                        }
                        refreshShortList()
                        return@launch
                    }
                }
            }
        }
    }

    private fun refreshShortList() {
        val settings = _ui.value.settings
        viewModelScope.launch {
            api.listShorts(settings).onSuccess { list ->
                _ui.update { it.copy(shorts = list) }
            }
        }
    }

    fun sendCurrentInput(voice: Boolean = false) {
        val text = _ui.value.inputText.trim()
        val images = _ui.value.attachedImages.map { it.dataUrl }
        val files = _ui.value.attachedFiles
        val replyTo = _ui.value.replyingTo
        if (text.isEmpty() && images.isEmpty() && files.isEmpty()) return

        val shortTarget = _ui.value.target as? ChatTarget.Short
        val liveTask = _ui.value.liveTask?.takeIf { it.isActive && shortTarget != null && it.convId == shortTarget.id }
        if (liveTask != null) {
            if (text.isEmpty()) return
            if (images.isNotEmpty() || files.isNotEmpty()) {
                _ui.update { it.copy(toast = "任务运行中插话仅支持文字") }
                return
            }
            val settings = _ui.value.settings
            _ui.update { it.copy(inputText = "", replyingTo = null) }
            viewModelScope.launch {
                api.steerTask(settings, liveTask.id, text).onSuccess { delivered ->
                    if (!delivered) {
                        _ui.update { st ->
                            val task = st.liveTask
                            if (task != null && task.id == liveTask.id) {
                                val queued = if (task.queued.any { it == text }) task.queued else task.queued + text
                                st.copy(liveTask = task.copy(queued = queued))
                            } else st
                        }
                    }
                }.onFailure { err ->
                    _ui.update {
                        it.copy(
                            inputText = if (it.inputText.isBlank()) text else it.inputText,
                            toast = err.message ?: "Steer failed"
                        )
                    }
                }
            }
            return
        }

        val stoppedTask = _ui.value.liveTask?.takeIf {
            shortTarget != null && it.convId == shortTarget.id && (it.state == "stopped" || it.state == "failed")
        }
        if (stoppedTask != null) {
            if (text.isEmpty()) return
            if (images.isNotEmpty() || files.isNotEmpty()) {
                _ui.update { it.copy(toast = "继续任务仅支持文字") }
                return
            }
            val settings = _ui.value.settings
            _ui.update { it.copy(inputText = "", replyingTo = null) }
            viewModelScope.launch {
                api.resumeTask(settings, stoppedTask.id, text).onSuccess {
                    _ui.update { st ->
                        val task = st.liveTask
                        if (task != null && task.id == stoppedTask.id) {
                            st.copy(liveTask = task.copy(state = "running", error = null))
                        } else st
                    }
                }.onFailure { err ->
                    _ui.update {
                        it.copy(
                            inputText = if (it.inputText.isBlank()) text else it.inputText,
                            toast = err.message ?: "Resume failed"
                        )
                    }
                }
            }
            return
        }

        _ui.update {
            it.copy(
                inputText = "",
                attachedImages = emptyList(),
                attachedFiles = emptyList(),
                replyingTo = null
            )
        }
        sendText(text, images, files, voice, replyTo)
    }

    private fun sendText(
        text: String,
        images: List<String>,
        files: List<AttachedFile>,
        voice: Boolean,
        replyTo: FairyMessage? = null
    ) {
        val settings = _ui.value.settings
        if (settings.token.isBlank()) {
            _ui.update { it.copy(showSettings = true, toast = "Configure server first") }
            return
        }

        val fallbackLabel = when {
            text.isNotEmpty() -> text
            files.isNotEmpty() -> files.joinToString(", ") { it.name }
            images.size > 1 -> "Look at these images"
            else -> "Look at this image"
        }

        when (val target = _ui.value.target) {
            is ChatTarget.Fairy -> {
                val optimistic = FairyMessage(
                    id = "local-${System.currentTimeMillis()}",
                    role = "user",
                    text = fallbackLabel,
                    atMs = System.currentTimeMillis(),
                    replyTo = replyTo?.let {
                        com.rikka.fairy.data.ReplyRef(it.id, it.role, it.text.take(80))
                    },
                    voice = voice,
                    isPending = true,
                    animateOnAppear = true
                )
                clearPendingFairyDelta()
                fairyInitialized = true
                fairyReplyAwaiting = true
                fairyAwaitingSinceMs = optimistic.atMs
                _ui.update {
                    it.copy(
                        fairyMessages = it.fairyMessages + optimistic,
                        fairyStream = StreamingState(active = true),
                        scrollToBottomTick = it.scrollToBottomTick + 1
                    )
                }
                startFairyReplyReconciliation()
                viewModelScope.launch {
                    api.sendFairyMessage(settings, text, images, files, voice, replyTo?.id).onFailure { err ->
                        fairyReplyAwaiting = false
                        fairyAwaitingSinceMs = 0L
                        stopFairyReplyPolling()
                        _ui.update {
                            it.copy(
                                fairyStream = StreamingState(),
                                toast = err.message ?: "Send failed"
                            )
                        }
                    }
                }
            }

            is ChatTarget.Short -> {
                val prevTurns = _ui.value.activeShort?.takeIf { it.id == target.id }?.turns?.size ?: 0
                _ui.update {
                    it.copy(
                        liveTask = null,
                        pendingShortQuestion = fallbackLabel,
                        streamingShortId = target.id,
                        shortStream = StreamingState(active = true, statusHint = "Thinking..."),
                        scrollToBottomTick = it.scrollToBottomTick + 1
                    )
                }
                viewModelScope.launch {
                    api.sendShortMessage(
                        settings = settings,
                        convId = target.id,
                        question = text,
                        deep = false,
                        voice = voice,
                        images = images,
                        files = files
                    ).onSuccess { resolvedConvId ->
                        _ui.update { st ->
                            st.copy(
                                streamingShortId = resolvedConvId,
                                target = if (st.target is ChatTarget.Short && st.target.id == target.id) {
                                    ChatTarget.Short(resolvedConvId, st.target.title)
                                } else st.target
                            )
                        }
                        startShortSyncFallback(resolvedConvId, prevTurns)
                    }.onFailure { err ->
                        _ui.update {
                            it.copy(
                                shortStream = StreamingState(active = false, error = err.message),
                                pendingShortQuestion = null,
                                toast = err.message ?: "Send failed"
                            )
                        }
                    }
                }
            }
        }
    }

    fun stopStreaming() {
        val settings = _ui.value.settings
        shortPollJob?.cancel()
        viewModelScope.launch {
            when (val target = _ui.value.target) {
                is ChatTarget.Fairy -> {
                    api.stopFairy(settings)
                    clearPendingFairyDelta()
                    fairyReplyAwaiting = false
                    fairyAwaitingSinceMs = 0L
                    stopFairyReplyPolling()
                    _ui.update { st ->
                        val s = st.fairyStream
                        st.copy(
                            fairyStream = if (s.text.isNotBlank()) s.copy(active = false, statusHint = null) else StreamingState()
                        )
                    }
                }
                is ChatTarget.Short -> {
                    api.stopShort(settings, target.id)
                    _ui.update { st ->
                        val task = st.liveTask?.takeIf { it.convId == target.id }
                        if (task != null) {
                            st.copy(shortStream = StreamingState())
                        } else {
                            val s = st.shortStream
                            st.copy(
                                shortStream = if (s.text.isNotBlank()) s.copy(active = false, statusHint = null) else StreamingState()
                            )
                        }
                    }
                }
            }
        }
    }

    fun attachImageUri(uri: Uri) {
        if (_ui.value.attachedImages.size >= 4) {
            _ui.update { it.copy(toast = "Up to 4 images") }
            return
        }
        viewModelScope.launch {
            val encoded = withContext(Dispatchers.IO) {
                runCatching {
                    val cr = getApplication<Application>().contentResolver
                    val rawBytes = cr.openInputStream(uri)?.use { it.readBytes() } ?: return@runCatching null
                    val original = BitmapFactory.decodeByteArray(rawBytes, 0, rawBytes.size) ?: return@runCatching null
                    val maxDim = 1600
                    val scaled = if (original.width > maxDim || original.height > maxDim) {
                        val scale = maxDim.toFloat() / maxOf(original.width, original.height)
                        Bitmap.createScaledBitmap(
                            original,
                            (original.width * scale).toInt().coerceAtLeast(1),
                            (original.height * scale).toInt().coerceAtLeast(1),
                            true
                        )
                    } else original
                    val baos = ByteArrayOutputStream()
                    scaled.compress(Bitmap.CompressFormat.JPEG, 82, baos)
                    val b64 = Base64.encodeToString(baos.toByteArray(), Base64.NO_WRAP)
                    AttachedImage(
                        id = "img-${System.currentTimeMillis()}-${_ui.value.attachedImages.size}",
                        dataUrl = "data:image/jpeg;base64,$b64",
                        preview = scaled
                    )
                }.getOrNull()
            }
            if (encoded != null) {
                _ui.update { it.copy(attachedImages = it.attachedImages + encoded) }
            } else {
                _ui.update { it.copy(toast = "Failed to load image") }
            }
        }
    }

    fun removeAttachedImage(id: String) {
        _ui.update { it.copy(attachedImages = it.attachedImages.filterNot { img -> img.id == id }) }
    }

    fun attachFileUri(uri: Uri) {
        if (_ui.value.attachedFiles.size >= 5) {
            _ui.update { it.copy(toast = "Up to 5 files") }
            return
        }
        val settings = _ui.value.settings
        if (settings.token.isBlank()) {
            _ui.update { it.copy(showSettings = true, toast = "Configure server first") }
            return
        }
        _ui.update { it.copy(isUploadingFile = true) }
        viewModelScope.launch {
            val readRes = withContext(Dispatchers.IO) {
                runCatching {
                    val cr = getApplication<Application>().contentResolver
                    var fileName = "file"
                    cr.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                        if (c.moveToFirst()) {
                            val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                            if (idx >= 0) fileName = c.getString(idx)?.takeIf { it.isNotBlank() } ?: "file"
                        }
                    }
                    val bytes = cr.openInputStream(uri)?.use { it.readBytes() }
                        ?: throw IllegalStateException("Cannot read file")
                    if (bytes.size > 16 * 1024 * 1024) {
                        throw IllegalStateException("File too large (max 16 MB)")
                    }
                    fileName to bytes
                }
            }
            readRes.onSuccess { (name, bytes) ->
                api.uploadAttachment(settings, name, bytes).onSuccess { uploaded ->
                    _ui.update {
                        it.copy(
                            attachedFiles = it.attachedFiles + uploaded,
                            isUploadingFile = false
                        )
                    }
                }.onFailure { err ->
                    _ui.update {
                        it.copy(
                            isUploadingFile = false,
                            toast = err.message ?: "File upload failed"
                        )
                    }
                }
            }.onFailure { err ->
                _ui.update {
                    it.copy(
                        isUploadingFile = false,
                        toast = err.message ?: "Failed to read file"
                    )
                }
            }
        }
    }

    fun removeAttachedFile(id: String) {
        _ui.update { it.copy(attachedFiles = it.attachedFiles.filterNot { f -> f.id == id }) }
    }

    fun startVoiceRecording(): Boolean {
        if (_ui.value.isRecording || _ui.value.isTranscribing) return false
        val ok = recorder.start()
        if (ok) {
            _ui.update { it.copy(isRecording = true) }
        } else {
            _ui.update { it.copy(toast = "Microphone permission required") }
        }
        return ok
    }

    fun cancelVoiceRecording() {
        recorder.cancel()
        _ui.update { it.copy(isRecording = false) }
    }

    fun finishVoiceRecording() {
        if (!_ui.value.isRecording) return
        val wav = recorder.stopAndBuildWav()
        _ui.update { it.copy(isRecording = false) }
        if (wav == null) {
            _ui.update { it.copy(toast = "Recording too short") }
            return
        }
        val settings = _ui.value.settings
        if (settings.token.isBlank()) {
            _ui.update { it.copy(showSettings = true, toast = "Configure server first") }
            return
        }
        _ui.update { it.copy(isTranscribing = true) }
        viewModelScope.launch {
            api.transcribeWav(settings, wav).onSuccess { text ->
                _ui.update { it.copy(isTranscribing = false) }
                if (text.isBlank()) {
                    _ui.update { it.copy(toast = "No speech detected") }
                } else if (settings.voiceAutoSend) {
                    val images = _ui.value.attachedImages.map { it.dataUrl }
                    val files = _ui.value.attachedFiles
                    val replyTo = _ui.value.replyingTo
                    _ui.update {
                        it.copy(attachedImages = emptyList(), attachedFiles = emptyList(), replyingTo = null)
                    }
                    sendText(text, images, files, voice = true, replyTo = replyTo)
                } else {
                    _ui.update {
                        val merged = if (it.inputText.isBlank()) text else "${it.inputText} $text"
                        it.copy(inputText = merged)
                    }
                }
            }.onFailure { err ->
                _ui.update {
                    it.copy(
                        isTranscribing = false,
                        toast = err.message ?: "Transcription failed"
                    )
                }
            }
        }
    }

    private fun mergeLatestFairy(existing: List<FairyMessage>, latest: List<FairyMessage>): List<FairyMessage> {
        if (existing.isEmpty() || latest.isEmpty()) return latest
        val latestIds = latest.mapTo(HashSet()) { it.id }
        val keptOlder = existing.filter { !it.isPending && it.id !in latestIds }
        // Only keep older messages that chronologically precede the oldest message in `latest`
        val oldestLatestAt = latest.first().atMs
        val prefix = keptOlder.filter { it.atMs <= oldestLatestAt }
        return prefix + latest
    }

    private fun mergeLatestFairyAnimated(
        existing: List<FairyMessage>,
        latest: List<FairyMessage>,
        animateNew: Boolean
    ): List<FairyMessage> {
        val existingById = existing.associateBy { it.id }
        val pendingUsers = existing.filter { it.isPending && it.role == "user" }
        val marked = latest.map { m ->
            val old = existingById[m.id]
            when {
                old != null -> m.copy(animateOnAppear = old.animateOnAppear)
                animateNew -> {
                    val isReplacement = m.role == "user" && pendingUsers.any {
                        it.text == m.text && kotlin.math.abs(it.atMs - m.atMs) <= 30_000L
                    }
                    m.copy(animateOnAppear = !isReplacement)
                }
                else -> m.copy(animateOnAppear = false)
            }
        }
        return mergeLatestFairy(existing, marked)
    }

    private fun scheduleClearFairyAnimationFlags() {
        fairyAnimateClearJob?.cancel()
        fairyAnimateClearJob = viewModelScope.launch {
            delay(1_400)
            _ui.update { st ->
                if (st.fairyMessages.none { it.animateOnAppear }) st
                else st.copy(fairyMessages = st.fairyMessages.map {
                    if (it.animateOnAppear) it.copy(animateOnAppear = false) else it
                })
            }
        }
    }

    private fun applyFairyPage(pageMessages: List<FairyMessage>) {
        val merged = mergeLatestFairyAnimated(_ui.value.fairyMessages, pageMessages, fairyInitialized)
        val hadAnimation = merged.any { it.animateOnAppear }
        _ui.update { it.copy(fairyMessages = merged) }
        fairyInitialized = true
        if (hadAnimation) scheduleClearFairyAnimationFlags()
    }

    private fun stopFairyReplyPolling() {
        fairyReplyPollJob?.cancel()
        fairyReplyPollJob = null
    }

    private fun clearFairyAwaiting() {
        fairyReplyAwaiting = false
        fairyAwaitingSinceMs = 0L
        stopFairyReplyPolling()
        clearPendingFairyDelta()
        _ui.update { it.copy(fairyStream = StreamingState()) }
    }

    private fun isFairyReplySettled(messages: List<FairyMessage>): Boolean {
        if (!fairyReplyAwaiting) return false
        val last = messages.lastOrNull() ?: return false
        return last.role == "fairy" &&
            (fairyAwaitingSinceMs <= 0L || last.atMs >= fairyAwaitingSinceMs - 1_500L)
    }

    private fun beginFairyAwaiting(sinceMs: Long = System.currentTimeMillis()) {
        if (!fairyReplyAwaiting) {
            fairyReplyAwaiting = true
            fairyAwaitingSinceMs = sinceMs
        } else if (fairyAwaitingSinceMs <= 0L) {
            fairyAwaitingSinceMs = sinceMs
        }
        startFairyReplyReconciliation()
    }

    private fun startFairyReplyReconciliation() {
        if (fairyReplyPollJob?.isActive == true) return
        fairyReplyPollJob = viewModelScope.launch {
            delay(1_200)
            repeat(90) {
                val settings = _ui.value.settings
                if (settings.token.isBlank()) return@launch
                val status = api.fairyStatus(settings).getOrNull()
                val page = api.fetchFairyMessages(settings, limit = 40).getOrNull()
                if (page != null) {
                    applyFairyPage(page.messages)
                    if (isFairyReplySettled(page.messages) && status?.running != true) {
                        clearFairyAwaiting()
                        return@launch
                    }
                }
                if (status?.running == false) {
                    // Only treat this as a finished silent turn once the backend has at
                    // least seen this user message; otherwise the turn has not started yet.
                    val pageHasOurUser = page?.messages?.lastOrNull()?.let { m ->
                        m.role == "user" && m.atMs >= fairyAwaitingSinceMs - 1_500L
                    } == true
                    val statusHasOurUser = status.lastMessageAtMs >= fairyAwaitingSinceMs - 1_500L
                    if (page == null || pageHasOurUser || statusHasOurUser) {
                        clearFairyAwaiting()
                        return@launch
                    }
                }
                delay(2_000)
            }
            fairyReplyAwaiting = false
            fairyAwaitingSinceMs = 0L
            fairyReplyPollJob = null
            _ui.update { it.copy(fairyStream = StreamingState()) }
        }
    }

    private fun flushPendingFairyDelta() {
        val chunk = synchronized(fairyDeltaLock) {
            val text = pendingFairyDelta.toString()
            pendingFairyDelta.clear()
            text
        }
        if (chunk.isNotEmpty()) {
            _ui.update {
                it.copy(
                    fairyStream = it.fairyStream.copy(
                        active = true,
                        text = it.fairyStream.text + chunk,
                        statusHint = null
                    )
                )
            }
        }
    }

    private fun clearPendingFairyDelta() {
        synchronized(fairyDeltaLock) { pendingFairyDelta.clear() }
        fairyDeltaJob?.cancel()
        fairyDeltaJob = null
    }

    private fun enqueueFairyDelta(delta: String) {
        if (delta.isNotEmpty()) {
            synchronized(fairyDeltaLock) { pendingFairyDelta.append(delta) }
        }
        if (fairyDeltaJob?.isActive == true) return
        fairyDeltaJob = viewModelScope.launch {
            while (true) {
                delay(45)
                flushPendingFairyDelta()
                val empty = synchronized(fairyDeltaLock) { pendingFairyDelta.isEmpty() }
                if (empty) break
            }
            fairyDeltaJob = null
            if (synchronized(fairyDeltaLock) { pendingFairyDelta.isNotEmpty() }) {
                enqueueFairyDelta("")
            }
        }
    }

    private fun handleSseEvent(event: String, raw: String) {
        val obj = runCatching { JSONObject(raw) }.getOrNull() ?: return
        when (event) {
            "fairy_stream" -> {
                when (obj.optString("kind")) {
                    "delta", "reasoning", "step" -> {
                        // Main chat shows only the final saved message; stream activity only
                        // tells us a turn is in progress (including one started on desktop).
                        beginFairyAwaiting()
                    }
                    "done" -> {
                        clearPendingFairyDelta()
                        viewModelScope.launch {
                            val page = api.fetchFairyMessages(_ui.value.settings, limit = 40).getOrNull()
                            if (page != null) {
                                applyFairyPage(page.messages)
                                if (isFairyReplySettled(page.messages)) {
                                    clearFairyAwaiting()
                                    return@launch
                                }
                            }
                            beginFairyAwaiting()
                        }
                    }
                    "error" -> {
                        val msg = obj.optString("message", "Reply error")
                        clearPendingFairyDelta()
                        fairyReplyAwaiting = false
                        fairyAwaitingSinceMs = 0L
                        stopFairyReplyPolling()
                        _ui.update {
                            it.copy(
                                fairyStream = StreamingState(),
                                toast = msg
                            )
                        }
                    }
                }
            }

            "fairy_changed" -> {
                viewModelScope.launch {
                    val page = api.fetchFairyMessages(_ui.value.settings, limit = 40).getOrNull()
                        ?: return@launch
                    applyFairyPage(page.messages)
                    if (isFairyReplySettled(page.messages)) {
                        clearFairyAwaiting()
                    } else if (page.messages.lastOrNull()?.role == "user") {
                        val last = page.messages.last()
                        if (fairyAwaitingSinceMs <= 0L) fairyAwaitingSinceMs = last.atMs
                        beginFairyAwaiting()
                    }
                }
            }

            "short_stream" -> {
                val convId = obj.optString("convId", "")
                val ev = obj.optJSONObject("event") ?: return
                when (ev.optString("kind")) {
                    "delta" -> {
                        val delta = ev.optString("text", "")
                        _ui.update {
                            it.copy(
                                streamingShortId = convId,
                                shortStream = it.shortStream.copy(
                                    active = true,
                                    text = it.shortStream.text + delta,
                                    statusHint = null
                                )
                            )
                        }
                    }
                    "reasoning" -> {
                        val r = ev.optString("text", "")
                        _ui.update {
                            it.copy(
                                streamingShortId = convId,
                                shortStream = it.shortStream.copy(
                                    active = true,
                                    reasoning = it.shortStream.reasoning + r,
                                    statusHint = "Thinking..."
                                )
                            )
                        }
                    }
                    "step" -> {
                        val label = ev.optJSONObject("step")?.optString("label").orEmpty()
                        _ui.update {
                            it.copy(
                                streamingShortId = convId,
                                shortStream = it.shortStream.copy(
                                    active = true,
                                    statusHint = label.ifBlank { "Working..." }
                                )
                            )
                        }
                    }
                    "delegate" -> {
                        _ui.update {
                            it.copy(
                                streamingShortId = convId,
                                shortStream = it.shortStream.copy(
                                    active = true,
                                    statusHint = "Handed off to agent..."
                                )
                            )
                        }
                    }
                    "done" -> {
                        val prevTurns = _ui.value.activeShort?.takeIf { it.id == convId }?.turns?.size ?: 0
                        // Keep streamed text on screen until the saved Turn is fetched so there is zero blank flash
                        _ui.update {
                            it.copy(shortStream = it.shortStream.copy(active = false, statusHint = null))
                        }
                        viewModelScope.launch {
                            delay(180)
                            refreshShortList()
                            val target = _ui.value.target
                            if (target is ChatTarget.Short && target.id == convId) {
                                loadShortDetail(convId, clearStreamIfTurnsGrewFrom = prevTurns)
                            }
                        }
                    }
                    "error" -> {
                        val msg = ev.optString("message", "Reply error")
                        _ui.update {
                            it.copy(
                                shortStream = StreamingState(active = false, error = msg),
                                pendingShortQuestion = null,
                                toast = msg
                            )
                        }
                    }
                }
            }

            "task_update" -> {
                val convId = obj.optString("convId", "")
                val taskObj = obj.optJSONObject("task") ?: return
                val task = api.parseTask(taskObj)
                val target = _ui.value.target
                if (target is ChatTarget.Short && target.id == convId) {
                    if (task.isActive) {
                        _ui.update { st ->
                            st.copy(
                                streamingShortId = convId,
                                liveTask = task,
                                pendingShortQuestion = null,
                                shortStream = StreamingState(active = true)
                            )
                        }
                    } else {
                        // Task finished (done / failed / stopped)
                        val keepTask = task.state == "stopped" || task.state == "failed"
                        val prevTurns = _ui.value.activeShort?.takeIf { it.id == convId }?.turns?.size ?: 0
                        _ui.update { st ->
                            st.copy(
                                liveTask = if (keepTask) task else null,
                                shortStream = StreamingState(),
                                toast = if (task.state == "failed") (task.error ?: "Task failed") else st.toast
                            )
                        }
                        refreshShortList()
                        loadShortDetail(convId, clearStreamIfTurnsGrewFrom = prevTurns)
                    }
                }
            }

            "short_changed" -> {
                val convId = obj.optString("convId", "")
                refreshShortList()
                val target = _ui.value.target
                if (target is ChatTarget.Short && (convId.isEmpty() || target.id == convId)) {
                    val prevTurns = _ui.value.activeShort?.takeIf { it.id == target.id }?.turns?.size ?: 0
                    // Do NOT blindly clear shortStream/pendingShortQuestion here!
                    // loadShortDetail checks whether a Codex/Agent task is still active or if turns actually grew.
                    loadShortDetail(target.id, clearStreamIfTurnsGrewFrom = prevTurns)
                }
            }

            "mobile_delivery" -> {
                val d = obj.optJSONObject("delivery")?.let(api::parseDelivery) ?: return
                if (d.id.isNotBlank()) ingestDelivery(d)
            }

            "model_changed" -> {
                val isShort = obj.optBoolean("short", false)
                refreshModelCatalog(short = isShort)
            }

            "sync" -> {
                refreshAll(silent = true)
            }
        }
    }

    private fun mergeDeliveryLists(local: List<MobileDelivery>, remote: List<MobileDelivery>): List<MobileDelivery> {
        val map = LinkedHashMap<String, MobileDelivery>()
        local.forEach { map[it.id] = it }
        remote.forEach { r ->
            val old = map[r.id]
            map[r.id] = if (old != null) r.copy(saved = old.saved, localPath = old.localPath) else r
        }
        return map.values.sortedBy { it.createdMs }
    }

    private fun ingestDelivery(d: MobileDelivery) {
        val merged = mergeDeliveryLists(_ui.value.deliveries, listOf(d))
        _ui.update { it.copy(deliveries = merged) }
        DeliveryStore.save(getApplication(), merged)
        ensureImagePreviews(merged)
    }

    private fun ensureImagePreviews(list: List<MobileDelivery>) {
        val settings = _ui.value.settings
        if (settings.token.isBlank()) return
        for (d in list) {
            if (d.kind != "image" || d.url.isNullOrBlank()) continue
            if (!d.localPath.isNullOrBlank() && File(d.localPath).isFile) continue
            if (!deliveryPreviewJobs.add(d.id)) continue
            viewModelScope.launch(Dispatchers.IO) {
                val dest = DeliveryStore.cacheFile(getApplication(), d)
                api.downloadDeliveryTo(settings, d.url, dest).onSuccess { file ->
                    _ui.update { st ->
                        val updated = st.deliveries.map { if (it.id == d.id) it.copy(localPath = file.absolutePath) else it }
                        DeliveryStore.save(getApplication(), updated)
                        st.copy(deliveries = updated)
                    }
                }
                deliveryPreviewJobs.remove(d.id)
            }
        }
    }

    fun saveDelivery(delivery: MobileDelivery) {
        val current = _ui.value.deliveries.firstOrNull { it.id == delivery.id } ?: delivery
        if (current.saved) return
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            val settings = _ui.value.settings
            var source = current.localPath?.let(::File)?.takeIf { it.isFile }
            if (source == null) {
                val url = current.url
                if (url.isNullOrBlank()) {
                    _ui.update { it.copy(toast = "Missing download URL") }
                    return@launch
                }
                val dest = DeliveryStore.cacheFile(app, current)
                source = api.downloadDeliveryTo(settings, url, dest).getOrNull()
                if (source == null) {
                    _ui.update { it.copy(toast = "Download failed") }
                    return@launch
                }
            }
            DeliveryStore.saveToDownloads(app, source, current).onSuccess {
                val updated = _ui.value.deliveries.map {
                    if (it.id == current.id) it.copy(saved = true, localPath = source.absolutePath) else it
                }
                DeliveryStore.save(app, updated)
                _ui.update { it.copy(deliveries = updated) }
                api.ackDelivery(settings, current.id)
            }.onFailure { err ->
                _ui.update { it.copy(toast = err.message ?: "Save failed") }
            }
        }
    }

    private fun withDeliveryFile(delivery: MobileDelivery, onReady: (File) -> Unit) {
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            val settings = _ui.value.settings
            val current = _ui.value.deliveries.firstOrNull { it.id == delivery.id } ?: delivery
            var file = current.localPath?.let(::File)?.takeIf { it.isFile }
            if (file == null) {
                val url = current.url
                if (url.isNullOrBlank()) {
                    _ui.update { it.copy(toast = "Missing download URL") }
                    return@launch
                }
                val dest = DeliveryStore.cacheFile(app, current)
                file = api.downloadDeliveryTo(settings, url, dest).getOrNull()
                if (file == null) {
                    _ui.update { it.copy(toast = "Download failed") }
                    return@launch
                }
                val localPath = file.absolutePath
                _ui.update { st ->
                    val updated = st.deliveries.map { if (it.id == current.id) it.copy(localPath = localPath) else it }
                    DeliveryStore.save(app, updated)
                    st.copy(deliveries = updated)
                }
            }
            val ready = file ?: return@launch
            withContext(Dispatchers.Main) { onReady(ready) }
        }
    }

    fun openDelivery(delivery: MobileDelivery) {
        withDeliveryFile(delivery) { file ->
            val app = getApplication<Application>()
            val uri = FileProvider.getUriForFile(app, "${app.packageName}.fileprovider", file)
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(uri, delivery.mime.ifBlank { "*/*" })
                clipData = android.content.ClipData.newRawUri(delivery.name, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            try {
                app.startActivity(intent)
            } catch (_: ActivityNotFoundException) {
                _ui.update { it.copy(toast = "没有可打开此文件的应用") }
            } catch (e: Exception) {
                _ui.update { it.copy(toast = e.message ?: "Open failed") }
            }
        }
    }

    fun shareDelivery(delivery: MobileDelivery) {
        withDeliveryFile(delivery) { file ->
            val app = getApplication<Application>()
            val uri = FileProvider.getUriForFile(app, "${app.packageName}.fileprovider", file)
            val send = Intent(Intent.ACTION_SEND).apply {
                type = delivery.mime.ifBlank { "*/*" }
                putExtra(Intent.EXTRA_STREAM, uri)
                clipData = android.content.ClipData.newRawUri(delivery.name, uri)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            val chooser = Intent.createChooser(send, "分享").apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            try {
                app.startActivity(chooser)
            } catch (e: Exception) {
                _ui.update { it.copy(toast = e.message ?: "Share failed") }
            }
        }
    }

    override fun onCleared() {
        fgSseCall?.cancel()
        fgSseJob?.cancel()
        recorder.cancel()
        super.onCleared()
    }
}

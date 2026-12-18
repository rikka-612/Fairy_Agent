package com.rikka.fairy.data

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.net.URLEncoder
import java.util.concurrent.TimeUnit

class ShortUnavailableException : IOException("Conversation not found")

class FairyApi {
    val client: OkHttpClient = OkHttpClient.Builder()
        .connectTimeout(12, TimeUnit.SECONDS)
        .readTimeout(60, TimeUnit.SECONDS)
        .writeTimeout(60, TimeUnit.SECONDS)
        .build()

    val downloadClient: OkHttpClient = OkHttpClient.Builder()
        .connectTimeout(15, TimeUnit.SECONDS)
        .readTimeout(0, TimeUnit.SECONDS)
        .writeTimeout(15, TimeUnit.SECONDS)
        .retryOnConnectionFailure(true)
        .build()

    val sseClient: OkHttpClient = OkHttpClient.Builder()
        .connectTimeout(12, TimeUnit.SECONDS)
        // The desktop sends a ping every 20 seconds. Reconnect a half-open socket.
        .readTimeout(55, TimeUnit.SECONDS)
        .writeTimeout(15, TimeUnit.SECONDS)
        .retryOnConnectionFailure(true)
        .build()

    private val jsonMedia = "application/json; charset=utf-8".toMediaType()
    private val wavMedia = "audio/wav".toMediaType()

    private fun baseUrl(settings: AppSettings): String {
        val raw = settings.serverUrl.trim().trimEnd('/')
        return if (raw.startsWith("http://") || raw.startsWith("https://")) raw else "http://$raw"
    }

    private fun Request.Builder.withAuth(settings: AppSettings): Request.Builder {
        if (settings.token.isNotBlank()) {
            header("Authorization", "Bearer ${settings.token.trim()}")
        }
        return this
    }

    suspend fun healthCheck(settings: AppSettings): Result<String> = withContext(Dispatchers.IO) {
        runCatching {
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/health")
                .get()
                .build()
            client.newCall(req).execute().use { resp ->
                if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                val body = resp.body?.string().orEmpty()
                val obj = JSONObject(body)
                val app = obj.optString("app", "Fairy")
                val ver = obj.optString("version", "")
                "$app $ver".trim()
            }
        }
    }

    suspend fun testAuth(settings: AppSettings): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/short/list")
                .withAuth(settings)
                .get()
                .build()
            client.newCall(req).execute().use { resp ->
                if (resp.code == 401) throw IOException("Invalid pairing token")
                if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
            }
        }
    }

    data class BootstrapData(
        val fairyPage: FairyPage,
        val shorts: List<ShortSummary>,
        val fairyModel: ModelState?,
        val shortModel: ModelState?,
        val voiceReady: Boolean,
        val deliveries: List<MobileDelivery> = emptyList()
    )

    suspend fun bootstrap(settings: AppSettings, limit: Int = 40): Result<BootstrapData> =
        withContext(Dispatchers.IO) {
            runCatching {
                val req = Request.Builder()
                    .url("${baseUrl(settings)}/api/bootstrap?limit=$limit")
                    .withAuth(settings)
                    .get()
                    .build()
                client.newCall(req).execute().use { resp ->
                    if (resp.code == 401) throw UnauthorizedException()
                    if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                    val root = JSONObject(resp.body?.string().orEmpty())
                    val fairyObj = root.optJSONObject("fairy") ?: JSONObject()
                    val msgs = parseFairyMessages(fairyObj.optJSONArray("messages"))
                    val hasMore = fairyObj.optBoolean("hasMore", false)
                    val shorts = parseShortSummaries(root.optJSONArray("shorts"))
                    val msObj = root.optJSONObject("modelState")
                    val fairyModel = msObj?.optJSONObject("fairy")?.let(::parseModelState)
                    val shortModel = msObj?.optJSONObject("short")?.let(::parseModelState)
                    val voiceObj = root.optJSONObject("voice") ?: JSONObject()
                    BootstrapData(
                        fairyPage = FairyPage(msgs, hasMore),
                        shorts = shorts,
                        fairyModel = fairyModel,
                        shortModel = shortModel,
                        voiceReady = voiceObj.optBoolean("ready", false),
                        deliveries = parseDeliveries(root.optJSONArray("deliveries"))
                    )
                }
            }
        }

    suspend fun fetchFairyMessages(
        settings: AppSettings,
        limit: Int = 40,
        before: String? = null
    ): Result<FairyPage> = withContext(Dispatchers.IO) {
        runCatching {
            val beforeParam = if (!before.isNullOrBlank()) {
                "&before=${URLEncoder.encode(before, "UTF-8")}"
            } else ""
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/fairy/messages?limit=$limit$beforeParam")
                .withAuth(settings)
                .get()
                .build()
            client.newCall(req).execute().use { resp ->
                if (resp.code == 401) throw UnauthorizedException()
                if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                val root = JSONObject(resp.body?.string().orEmpty())
                FairyPage(
                    messages = parseFairyMessages(root.optJSONArray("messages")),
                    hasMore = root.optBoolean("hasMore", false)
                )
            }
        }
    }

    suspend fun fairyStatus(settings: AppSettings): Result<FairyStatus> =
        withContext(Dispatchers.IO) {
            runCatching {
                val req = Request.Builder()
                    .url("${baseUrl(settings)}/api/fairy/status")
                    .withAuth(settings)
                    .get()
                    .build()
                client.newCall(req).execute().use { resp ->
                    if (resp.code == 401) throw UnauthorizedException()
                    if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                    val root = JSONObject(resp.body?.string().orEmpty())
                    FairyStatus(
                        running = root.optBoolean("running", false),
                        lastMessageId = root.optString("lastMessageId", ""),
                        lastMessageAtMs = root.optLong("lastMessageAtMs", 0L)
                    )
                }
            }
        }

    suspend fun fetchModelState(
        settings: AppSettings,
        short: Boolean,
        fetch: Boolean = true
    ): Result<ModelState> = withContext(Dispatchers.IO) {
        runCatching {
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/model?short=$short&fetch=$fetch")
                .withAuth(settings)
                .get()
                .build()
            client.newCall(req).execute().use { resp ->
                if (resp.code == 401) throw UnauthorizedException()
                if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                parseModelState(JSONObject(resp.body?.string().orEmpty()))
            }
        }
    }

    suspend fun setModel(
        settings: AppSettings,
        model: String,
        effort: String?,
        short: Boolean
    ): Result<ModelState> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = JSONObject().apply {
                put("model", model)
                if (effort != null) put("effort", effort)
                put("short", short)
            }
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/model")
                .withAuth(settings)
                .post(payload.toString().toRequestBody(jsonMedia))
                .build()
            client.newCall(req).execute().use { resp ->
                if (resp.code == 401) throw UnauthorizedException()
                val body = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) {
                    val err = runCatching { JSONObject(body).optString("error") }.getOrNull()
                    throw IOException(err?.takeIf { it.isNotBlank() } ?: "Model switch failed")
                }
                parseModelState(JSONObject(body))
            }
        }
    }

    suspend fun uploadAttachment(
        settings: AppSettings,
        name: String,
        bytes: ByteArray
    ): Result<AttachedFile> = withContext(Dispatchers.IO) {
        runCatching {
            val b64 = android.util.Base64.encodeToString(bytes, android.util.Base64.NO_WRAP)
            val payload = JSONObject().apply {
                put("name", name)
                put("dataBase64", b64)
            }
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/attachment")
                .withAuth(settings)
                .post(payload.toString().toRequestBody(jsonMedia))
                .build()
            client.newCall(req).execute().use { resp ->
                if (resp.code == 401) throw UnauthorizedException()
                val body = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) {
                    val err = runCatching { JSONObject(body).optString("error") }.getOrNull()
                    throw IOException(err?.takeIf { it.isNotBlank() } ?: "Upload failed (${resp.code})")
                }
                val obj = JSONObject(body)
                AttachedFile(
                    id = "file-${System.currentTimeMillis()}-${obj.optString("name", name)}",
                    name = obj.optString("name", name),
                    path = obj.optString("path", ""),
                    size = obj.optLong("size", bytes.size.toLong())
                )
            }
        }
    }

    suspend fun sendFairyMessage(
        settings: AppSettings,
        text: String,
        images: List<String> = emptyList(),
        files: List<AttachedFile> = emptyList(),
        voice: Boolean = false,
        replyTo: String? = null
    ): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = JSONObject().apply {
                put("text", text)
                put("voice", voice)
                if (!replyTo.isNullOrBlank()) put("replyTo", replyTo)
                if (images.isNotEmpty()) put("images", JSONArray(images))
                if (files.isNotEmpty()) {
                    val arr = JSONArray()
                    files.forEach { f ->
                        arr.put(JSONObject().apply {
                            put("name", f.name)
                            put("path", f.path)
                            put("size", f.size)
                        })
                    }
                    put("files", arr)
                }
            }
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/fairy/send")
                .withAuth(settings)
                .post(payload.toString().toRequestBody(jsonMedia))
                .build()
            client.newCall(req).execute().use { resp ->
                if (resp.code == 401) throw UnauthorizedException()
                if (!resp.isSuccessful) {
                    val err = runCatching {
                        JSONObject(resp.body?.string().orEmpty()).optString("error")
                    }.getOrNull()
                    throw IOException(err?.takeIf { it.isNotBlank() } ?: "Send failed (${resp.code})")
                }
            }
        }
    }

    suspend fun stopFairy(settings: AppSettings) = withContext(Dispatchers.IO) {
        runCatching {
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/fairy/stop")
                .withAuth(settings)
                .post("{}".toRequestBody(jsonMedia))
                .build()
            client.newCall(req).execute().close()
        }
    }

    suspend fun listShorts(settings: AppSettings): Result<List<ShortSummary>> =
        withContext(Dispatchers.IO) {
            runCatching {
                val req = Request.Builder()
                    .url("${baseUrl(settings)}/api/short/list")
                    .withAuth(settings)
                    .get()
                    .build()
                client.newCall(req).execute().use { resp ->
                    if (resp.code == 401) throw UnauthorizedException()
                    if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                    val root = JSONObject(resp.body?.string().orEmpty())
                    parseShortSummaries(root.optJSONArray("shorts"))
                }
            }
        }

    suspend fun fetchShortDetail(settings: AppSettings, convId: String): Result<ShortDetail> =
        withContext(Dispatchers.IO) {
            runCatching {
                val req = Request.Builder()
                    .url("${baseUrl(settings)}/api/short/$convId")
                    .withAuth(settings)
                    .get()
                    .build()
                // Bound a stalled detail fetch so it cannot hold the next selection for a minute.
                val call = client.newCall(req)
                call.timeout().timeout(12, TimeUnit.SECONDS)
                call.execute().use { resp ->
                    if (resp.code == 401) throw UnauthorizedException()
                    if (resp.code == 404) throw ShortUnavailableException()
                    if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                    val obj = JSONObject(resp.body?.string().orEmpty())
                    val turnsArr = obj.optJSONArray("turns") ?: JSONArray()
                    val turns = buildList {
                        for (i in 0 until turnsArr.length()) {
                            val t = turnsArr.optJSONObject(i) ?: continue
                            val msgs = buildList {
                                val arr = t.optJSONArray("messages")
                                if (arr != null) {
                                    for (j in 0 until arr.length()) {
                                        val m = arr.optJSONObject(j) ?: continue
                                        val text = m.optString("text", "")
                                        if (text.isBlank()) continue
                                        add(
                                            TaskMessage(
                                                id = m.optString("id", "tm-$j"),
                                                role = m.optString("role", "agent").ifBlank { "agent" },
                                                text = text,
                                                stepCount = m.optInt("stepCount", 0)
                                            )
                                        )
                                    }
                                }
                            }
                            add(
                                ShortTurn(
                                    question = t.optString("question", ""),
                                    answer = t.optString("answer", ""),
                                    model = t.optString("model", ""),
                                    startedMs = if (t.has("startedMs")) t.optLong("startedMs") else null,
                                    screen = t.optBoolean("screen", false),
                                    messages = msgs
                                )
                            )
                        }
                    }
                    val taskObj = obj.optJSONObject("task")
                    val activeTask = taskObj?.let { parseTask(it) }
                    ShortDetail(
                        id = obj.optString("id", convId),
                        title = obj.optString("title", "Conversation"),
                        turns = turns,
                        isAgent = obj.optBoolean("isAgent", false),
                        byFairy = obj.optBoolean("byFairy", false),
                        updatedAt = obj.optLong("updatedAt", 0L),
                        activeTask = activeTask
                    )
                }
            }
        }

    suspend fun createShort(settings: AppSettings): Result<ShortDetail> =
        withContext(Dispatchers.IO) {
            runCatching {
                val req = Request.Builder()
                    .url("${baseUrl(settings)}/api/short/new")
                    .withAuth(settings)
                    .post("{}".toRequestBody(jsonMedia))
                    .build()
                client.newCall(req).execute().use { resp ->
                    if (resp.code == 401) throw UnauthorizedException()
                    if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                    val obj = JSONObject(resp.body?.string().orEmpty())
                    ShortDetail(
                        id = obj.optString("id"),
                        title = "New conversation",
                        turns = emptyList(),
                        isAgent = false,
                        byFairy = false,
                        updatedAt = obj.optLong("updatedAt", System.currentTimeMillis() / 1000)
                    )
                }
            }
        }

    suspend fun sendShortMessage(
        settings: AppSettings,
        convId: String,
        question: String,
        deep: Boolean = false,
        voice: Boolean = false,
        images: List<String> = emptyList(),
        files: List<AttachedFile> = emptyList()
    ): Result<String> = withContext(Dispatchers.IO) {
        runCatching {
            val payload = JSONObject().apply {
                put("question", question)
                put("deep", deep)
                put("voice", voice)
                if (images.isNotEmpty()) put("images", JSONArray(images))
                if (files.isNotEmpty()) {
                    val arr = JSONArray()
                    files.forEach { f ->
                        arr.put(JSONObject().apply {
                            put("name", f.name)
                            put("path", f.path)
                            put("size", f.size)
                        })
                    }
                    put("files", arr)
                }
            }
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/short/$convId/send")
                .withAuth(settings)
                .post(payload.toString().toRequestBody(jsonMedia))
                .build()
            client.newCall(req).execute().use { resp ->
                if (resp.code == 401) throw UnauthorizedException()
                val body = resp.body?.string().orEmpty()
                if (!resp.isSuccessful) {
                    val err = runCatching { JSONObject(body).optString("error") }.getOrNull()
                    throw IOException(err?.takeIf { it.isNotBlank() } ?: "Send failed (${resp.code})")
                }
                JSONObject(body).optString("convId", convId)
            }
        }
    }

    suspend fun deleteShort(settings: AppSettings, convId: String): Result<Unit> =
        withContext(Dispatchers.IO) {
            runCatching {
                val req = Request.Builder()
                    .url("${baseUrl(settings)}/api/short/$convId")
                    .withAuth(settings)
                    .delete()
                    .build()
                client.newCall(req).execute().use { resp ->
                    if (resp.code == 401) throw UnauthorizedException()
                    if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                }
            }
        }

    suspend fun stopShort(settings: AppSettings, convId: String? = null) = withContext(Dispatchers.IO) {
        runCatching {
            val payload = JSONObject().apply {
                if (!convId.isNullOrBlank()) put("convId", convId)
            }
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/short/stop")
                .withAuth(settings)
                .post(payload.toString().toRequestBody(jsonMedia))
                .build()
            client.newCall(req).execute().use { resp ->
                if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
            }
        }
    }

    suspend fun resumeTask(settings: AppSettings, taskId: String, message: String): Result<Unit> =
        withContext(Dispatchers.IO) {
            runCatching {
                val payload = JSONObject().apply {
                    put("taskId", taskId)
                    put("message", message)
                }
                val req = Request.Builder()
                    .url("${baseUrl(settings)}/api/task/resume")
                    .withAuth(settings)
                    .post(payload.toString().toRequestBody(jsonMedia))
                    .build()
                client.newCall(req).execute().use { resp ->
                    if (resp.code == 401) throw UnauthorizedException()
                    val body = resp.body?.string().orEmpty()
                    if (!resp.isSuccessful) {
                        val err = runCatching { JSONObject(body).optString("error") }.getOrNull()
                        throw IOException(err?.takeIf { it.isNotBlank() } ?: "Resume failed (${resp.code})")
                    }
                }
            }
        }

    suspend fun steerTask(settings: AppSettings, taskId: String, message: String): Result<Boolean> =
        withContext(Dispatchers.IO) {
            runCatching {
                val payload = JSONObject().apply {
                    put("taskId", taskId)
                    put("message", message)
                }
                val req = Request.Builder()
                    .url("${baseUrl(settings)}/api/task/steer")
                    .withAuth(settings)
                    .post(payload.toString().toRequestBody(jsonMedia))
                    .build()
                client.newCall(req).execute().use { resp ->
                    if (resp.code == 401) throw UnauthorizedException()
                    val body = resp.body?.string().orEmpty()
                    if (!resp.isSuccessful) {
                        val err = runCatching { JSONObject(body).optString("error") }.getOrNull()
                        throw IOException(err?.takeIf { it.isNotBlank() } ?: "Steer failed (${resp.code})")
                    }
                    JSONObject(body).optBoolean("delivered", false)
                }
            }
        }

    suspend fun transcribeWav(settings: AppSettings, wavBytes: ByteArray): Result<String> =
        withContext(Dispatchers.IO) {
            runCatching {
                val req = Request.Builder()
                    .url("${baseUrl(settings)}/api/voice/transcribe")
                    .withAuth(settings)
                    .post(wavBytes.toRequestBody(wavMedia))
                    .build()
                client.newCall(req).execute().use { resp ->
                    if (resp.code == 401) throw UnauthorizedException()
                    val body = resp.body?.string().orEmpty()
                    if (!resp.isSuccessful) {
                        val err = runCatching { JSONObject(body).optString("error") }.getOrNull()
                        throw IOException(err?.takeIf { it.isNotBlank() } ?: "Transcription failed (${resp.code})")
                    }
                    JSONObject(body).optString("text", "").trim()
                }
            }
        }

    fun buildSseRequest(settings: AppSettings): Request {
        return Request.Builder()
            .url("${baseUrl(settings)}/api/events")
            .withAuth(settings)
            .header("Accept", "text/event-stream")
            .get()
            .build()
    }

    private fun parseModelState(obj: JSONObject): ModelState {
        val modelsArr = obj.optJSONArray("models") ?: JSONArray()
        val models = buildList {
            for (i in 0 until modelsArr.length()) {
                val m = modelsArr.optJSONObject(i) ?: continue
                val effArr = m.optJSONArray("efforts") ?: JSONArray()
                val effs = buildList {
                    for (j in 0 until effArr.length()) add(effArr.optString(j, ""))
                }
                val slug = m.optString("slug", "")
                val name = m.optString("displayName", slug).ifBlank { slug }
                if (slug.isNotBlank()) add(ModelOption(slug, name, effs))
            }
        }
        val effArr = obj.optJSONArray("efforts") ?: JSONArray()
        val efforts = buildList {
            for (i in 0 until effArr.length()) add(effArr.optString(i, ""))
        }
        return ModelState(
            mode = obj.optString("mode", ""),
            models = models,
            model = obj.optString("model", ""),
            effort = obj.optString("effort", ""),
            efforts = efforts
        )
    }

    private fun parseFairyMessages(arr: JSONArray?): List<FairyMessage> {
        if (arr == null) return emptyList()
        return buildList {
            for (i in 0 until arr.length()) {
                val m = arr.optJSONObject(i) ?: continue
                val role = m.optString("role", "")
                if (role != "user" && role != "fairy") continue
                val replyObj = m.optJSONObject("replyTo")
                val replyRef = if (replyObj != null) {
                    ReplyRef(
                        id = replyObj.optString("id", ""),
                        role = replyObj.optString("role", ""),
                        text = replyObj.optString("text", "")
                    )
                } else null
                add(
                    FairyMessage(
                        id = m.optString("id", "m-$i"),
                        role = role,
                        text = m.optString("text", ""),
                        atMs = m.optLong("atMs", 0L),
                        reaction = m.optString("reaction").takeIf { it.isNotBlank() && it != "null" },
                        replyTo = replyRef,
                        voice = m.optBoolean("voice", false)
                    )
                )
            }
        }
    }

    fun parseTask(t: JSONObject): ActiveShortTask {
        val state = t.optString("state", "")
        val steps = buildList {
            val arr = t.optJSONArray("steps")
            if (arr != null) {
                for (i in 0 until arr.length()) {
                    val s = arr.optJSONObject(i) ?: continue
                    add(
                        TaskStep(
                            id = s.optString("id", "step-$i"),
                            kind = s.optString("kind", "tool"),
                            text = s.optString("text", ""),
                            stepType = if (s.isNull("stepType")) null else s.optString("stepType").takeIf { it.isNotBlank() },
                            detail = if (s.isNull("detail")) null else s.optString("detail").takeIf { it.isNotBlank() },
                            ok = if (s.isNull("ok")) null else s.optBoolean("ok"),
                            durMs = if (s.isNull("durMs")) null else s.optLong("durMs")
                        )
                    )
                }
            }
        }
        val messages = buildList {
            val arr = t.optJSONArray("messages")
            if (arr != null) {
                for (i in 0 until arr.length()) {
                    val m = arr.optJSONObject(i) ?: continue
                    val text = m.optString("text", "")
                    if (text.isBlank()) continue
                    add(
                        TaskMessage(
                            id = m.optString("id", "msg-$i"),
                            role = m.optString("role", "agent").ifBlank { "agent" },
                            text = text,
                            stepCount = m.optInt("stepCount", 0)
                        )
                    )
                }
            }
        }
        val queued = buildList {
            val arr = t.optJSONArray("queued")
            if (arr != null) {
                for (i in 0 until arr.length()) {
                    val q = arr.optString(i, "").trim()
                    if (q.isNotEmpty()) add(q)
                }
            }
        }
        val summary = if (t.isNull("summary")) null else t.optString("summary").takeIf { it.isNotBlank() }
        val lastStep = steps.lastOrNull { it.text.isNotBlank() }?.text
        val hint = when (state) {
            "needsApproval" -> "Waiting for desktop approval..."
            "running" -> summary ?: lastStep ?: "Working..."
            else -> null
        }
        return ActiveShortTask(
            id = t.optString("id", ""),
            convId = t.optString("convId", ""),
            question = t.optString("question", ""),
            state = state,
            answer = t.optString("answer", ""),
            statusHint = hint,
            error = t.optString("error").takeIf { it.isNotBlank() && it != "null" },
            summary = summary,
            messages = messages,
            queued = queued,
            steps = steps,
            startedMs = t.optLong("startedMs", 0L),
            endedMs = if (t.isNull("endedMs")) null else t.optLong("endedMs")
        )
    }

    suspend fun fetchDeliveries(settings: AppSettings): Result<List<MobileDelivery>> = withContext(Dispatchers.IO) {
        runCatching {
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/mobile/deliveries")
                .withAuth(settings)
                .get()
                .build()
            client.newCall(req).execute().use { resp ->
                if (resp.code == 401) throw UnauthorizedException()
                if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                val root = JSONObject(resp.body?.string().orEmpty())
                parseDeliveries(root.optJSONArray("deliveries"))
            }
        }
    }

    suspend fun ackDelivery(settings: AppSettings, id: String): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/mobile/deliveries/${URLEncoder.encode(id, "UTF-8")}/ack")
                .withAuth(settings)
                .post("{}".toRequestBody(jsonMedia))
                .build()
            client.newCall(req).execute().use { resp ->
                if (resp.code == 401) throw UnauthorizedException()
                if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
            }
        }
    }

    suspend fun downloadDeliveryTo(settings: AppSettings, urlPath: String, dest: File): Result<File> = withContext(Dispatchers.IO) {
        runCatching {
            dest.parentFile?.mkdirs()
            val fullUrl = if (urlPath.startsWith("http://") || urlPath.startsWith("https://")) urlPath else baseUrl(settings) + urlPath
            val req = Request.Builder().url(fullUrl).withAuth(settings).get().build()
            downloadClient.newCall(req).execute().use { resp ->
                if (resp.code == 401) throw UnauthorizedException()
                if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                val body = resp.body ?: throw IOException("Empty body")
                // Publish only a complete download. Readers may retain the previous cache path.
                val part = File.createTempFile("delivery-", ".part", dest.parentFile)
                try {
                    body.byteStream().use { input ->
                        FileOutputStream(part).use { output -> input.copyTo(output, 64 * 1024) }
                    }
                    if (!part.renameTo(dest)) throw IOException("无法完成缓存写入")
                } finally {
                    part.delete()
                }
            }
            dest
        }
    }

    fun parseDelivery(d: JSONObject): MobileDelivery = MobileDelivery(
        id = d.optString("id", ""),
        name = d.optString("name", "file"),
        size = d.optLong("size", 0L),
        mime = d.optString("mime", "application/octet-stream"),
        kind = d.optString("kind", "file"),
        caption = if (d.isNull("caption")) null else d.optString("caption").takeIf { it.isNotBlank() },
        target = d.optString("target", "main").ifBlank { "main" },
        createdMs = d.optLong("createdMs", 0L),
        url = if (d.isNull("url")) null else d.optString("url").takeIf { it.isNotBlank() },
        // Save state and local paths belong only to this device.
        saved = false
    )

    private fun parseDeliveries(arr: JSONArray?): List<MobileDelivery> {
        if (arr == null) return emptyList()
        return buildList {
            for (i in 0 until arr.length()) {
                val d = arr.optJSONObject(i) ?: continue
                val parsed = parseDelivery(d)
                if (parsed.id.isNotBlank()) add(parsed)
            }
        }
    }

    private fun parseShortSummaries(arr: JSONArray?): List<ShortSummary> {
        if (arr == null) return emptyList()
        return buildList {
            for (i in 0 until arr.length()) {
                val s = arr.optJSONObject(i) ?: continue
                add(
                    ShortSummary(
                        id = s.optString("id", ""),
                        title = s.optString("title", "Untitled").ifBlank { "Untitled" },
                        app = s.optString("app", ""),
                        turnCount = s.optInt("turnCount", 0),
                        isAgent = s.optBoolean("isAgent", false),
                        byFairy = s.optBoolean("byFairy", false),
                        updatedAt = s.optLong("updatedAt", 0L)
                    )
                )
            }
        }
    }
}

class UnauthorizedException : IOException("Invalid pairing token")

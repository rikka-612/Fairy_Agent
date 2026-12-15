package com.rikka.fairy.data

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import org.json.JSONArray
import org.json.JSONObject
import java.io.IOException
import java.net.URLEncoder
import java.util.concurrent.TimeUnit

class FairyApi {
    val client: OkHttpClient = OkHttpClient.Builder()
        .connectTimeout(12, TimeUnit.SECONDS)
        .readTimeout(60, TimeUnit.SECONDS)
        .writeTimeout(60, TimeUnit.SECONDS)
        .build()

    val sseClient: OkHttpClient = OkHttpClient.Builder()
        .connectTimeout(12, TimeUnit.SECONDS)
        .readTimeout(0, TimeUnit.SECONDS)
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
        val voiceReady: Boolean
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
                        voiceReady = voiceObj.optBoolean("ready", false)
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
                client.newCall(req).execute().use { resp ->
                    if (resp.code == 401) throw UnauthorizedException()
                    if (!resp.isSuccessful) throw IOException("HTTP ${resp.code}")
                    val obj = JSONObject(resp.body?.string().orEmpty())
                    val turnsArr = obj.optJSONArray("turns") ?: JSONArray()
                    val turns = buildList {
                        for (i in 0 until turnsArr.length()) {
                            val t = turnsArr.optJSONObject(i) ?: continue
                            add(
                                ShortTurn(
                                    question = t.optString("question", ""),
                                    answer = t.optString("answer", ""),
                                    model = t.optString("model", ""),
                                    startedMs = if (t.has("startedMs")) t.optLong("startedMs") else null,
                                    screen = t.optBoolean("screen", false)
                                )
                            )
                        }
                    }
                    val taskObj = obj.optJSONObject("task")
                    val activeTask = taskObj?.let { parseTask(it) }?.takeIf { it.isActive }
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

    suspend fun stopShort(settings: AppSettings) = withContext(Dispatchers.IO) {
        runCatching {
            val req = Request.Builder()
                .url("${baseUrl(settings)}/api/short/stop")
                .withAuth(settings)
                .post("{}".toRequestBody(jsonMedia))
                .build()
            client.newCall(req).execute().close()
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
        val stepsArr = t.optJSONArray("steps")
        var lastStep: String? = null
        if (stepsArr != null && stepsArr.length() > 0) {
            for (i in stepsArr.length() - 1 downTo 0) {
                val s = stepsArr.optJSONObject(i) ?: continue
                val txt = s.optString("text", "").trim()
                if (txt.isNotEmpty()) {
                    lastStep = txt
                    break
                }
            }
        }
        val hint = when (state) {
            "needsApproval" -> "Waiting for desktop approval..."
            "running" -> lastStep ?: "Working..."
            else -> null
        }
        return ActiveShortTask(
            id = t.optString("id", ""),
            convId = t.optString("convId", ""),
            question = t.optString("question", ""),
            state = state,
            answer = t.optString("answer", ""),
            statusHint = hint,
            error = t.optString("error").takeIf { it.isNotBlank() && it != "null" }
        )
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

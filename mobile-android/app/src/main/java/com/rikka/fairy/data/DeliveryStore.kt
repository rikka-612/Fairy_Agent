package com.rikka.fairy.data

import android.content.ContentValues
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream

object DeliveryStore {
    private const val PREF = "fairy_deliveries"
    private const val KEY = "items"

    fun load(context: Context): List<MobileDelivery> {
        val raw = context.getSharedPreferences(PREF, Context.MODE_PRIVATE).getString(KEY, null) ?: return emptyList()
        return runCatching {
            val arr = JSONArray(raw)
            buildList {
                for (i in 0 until arr.length()) {
                    val o = arr.optJSONObject(i) ?: continue
                    val id = o.optString("id", "")
                    if (id.isBlank()) continue
                    add(
                        MobileDelivery(
                            id = id,
                            name = o.optString("name", "file"),
                            size = o.optLong("size", 0L),
                            mime = o.optString("mime", "application/octet-stream"),
                            kind = o.optString("kind", "file"),
                            caption = if (o.isNull("caption")) null else o.optString("caption").takeIf { it.isNotBlank() },
                            target = o.optString("target", "main").ifBlank { "main" },
                            createdMs = o.optLong("createdMs", 0L),
                            url = if (o.isNull("url")) null else o.optString("url").takeIf { it.isNotBlank() },
                            saved = o.optBoolean("saved", false),
                            localPath = if (o.isNull("localPath")) null else o.optString("localPath").takeIf { it.isNotBlank() }
                        )
                    )
                }
            }
        }.getOrDefault(emptyList())
    }

    fun save(context: Context, items: List<MobileDelivery>) {
        val arr = JSONArray()
        for (d in items) {
            arr.put(JSONObject().apply {
                put("id", d.id)
                put("name", d.name)
                put("size", d.size)
                put("mime", d.mime)
                put("kind", d.kind)
                if (d.caption != null) put("caption", d.caption)
                put("target", d.target)
                put("createdMs", d.createdMs)
                if (d.url != null) put("url", d.url)
                put("saved", d.saved)
                if (d.localPath != null) put("localPath", d.localPath)
            })
        }
        context.getSharedPreferences(PREF, Context.MODE_PRIVATE).edit().putString(KEY, arr.toString()).apply()
    }

    fun cacheFile(context: Context, d: MobileDelivery): File {
        val safe = d.name.map { c ->
            if (c.isLetterOrDigit() || c == '.' || c == '-' || c == '_') c else '_'
        }.joinToString("").ifBlank { "file" }
        return File(File(context.cacheDir, "delivery_cache/${d.id}"), safe)
    }

    fun decodePreview(path: String?, maxDim: Int = 1200): Bitmap? {
        if (path.isNullOrBlank()) return null
        val file = File(path)
        if (!file.isFile) return null
        return runCatching {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeFile(path, bounds)
            var sample = 1
            while (bounds.outWidth / sample > maxDim || bounds.outHeight / sample > maxDim) sample *= 2
            val opts = BitmapFactory.Options().apply { inSampleSize = sample }
            BitmapFactory.decodeFile(path, opts)
        }.getOrNull()
    }

    fun saveToDownloads(context: Context, source: File, d: MobileDelivery): Result<String> = runCatching {
        if (!source.isFile) error("文件不存在")
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val isImage = d.kind == "image" || d.mime.startsWith("image/")
            val collection = if (isImage) MediaStore.Images.Media.EXTERNAL_CONTENT_URI else MediaStore.Downloads.EXTERNAL_CONTENT_URI
            val relative = if (isImage) "${Environment.DIRECTORY_PICTURES}/Fairy" else "${Environment.DIRECTORY_DOWNLOADS}/Fairy"
            val values = ContentValues().apply {
                put(MediaStore.MediaColumns.DISPLAY_NAME, d.name)
                put(MediaStore.MediaColumns.MIME_TYPE, d.mime)
                put(MediaStore.MediaColumns.RELATIVE_PATH, relative)
                put(MediaStore.MediaColumns.IS_PENDING, 1)
            }
            val resolver = context.contentResolver
            val uri = resolver.insert(collection, values) ?: error("无法创建保存文件")
            resolver.openOutputStream(uri)?.use { out ->
                source.inputStream().use { input -> input.copyTo(out, 64 * 1024) }
            } ?: error("无法写入保存文件")
            values.clear()
            values.put(MediaStore.MediaColumns.IS_PENDING, 0)
            resolver.update(uri, values, null, null)
            uri.toString()
        } else {
            val dir = File(context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: context.filesDir, "Fairy").apply { mkdirs() }
            var dest = File(dir, d.name)
            var i = 2
            while (dest.exists()) {
                val dot = d.name.lastIndexOf('.')
                val stem = if (dot > 0) d.name.substring(0, dot) else d.name
                val ext = if (dot > 0) d.name.substring(dot) else ""
                dest = File(dir, "$stem ($i)$ext")
                i++
            }
            source.inputStream().use { input -> FileOutputStream(dest).use { out -> input.copyTo(out, 64 * 1024) } }
            dest.absolutePath
        }
    }

    fun formatSize(bytes: Long): String {
        if (bytes < 1024) return "$bytes B"
        val kb = bytes / 1024.0
        if (kb < 1024) return String.format("%.1f KB", kb)
        val mb = kb / 1024.0
        if (mb < 1024) return String.format("%.1f MB", mb)
        return String.format("%.1f GB", mb / 1024.0)
    }
}

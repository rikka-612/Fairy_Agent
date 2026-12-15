package com.rikka.fairy.data

import android.content.Context
import android.content.SharedPreferences

class Prefs(context: Context) {
    private val sp: SharedPreferences =
        context.getSharedPreferences("fairy_mobile_prefs", Context.MODE_PRIVATE)

    fun load(): AppSettings {
        val rawTheme = sp.getString(KEY_THEME, "light") ?: "light"
        val normalizedTheme = if (rawTheme == "zzz" || rawTheme == "dark") "zzz" else "light"
        return AppSettings(
            serverUrl = sp.getString(KEY_SERVER_URL, "http://100.82.60.92:18731")
                ?.trim()?.trimEnd('/') ?: "http://100.82.60.92:18731",
            token = sp.getString(KEY_TOKEN, "")?.trim() ?: "",
            voiceAutoSend = sp.getBoolean(KEY_VOICE_AUTO_SEND, true),
            backgroundSync = sp.getBoolean(KEY_BG_SYNC, true),
            showFairyTasks = sp.getBoolean(KEY_SHOW_FAIRY_TASKS, false),
            themeMode = normalizedTheme,
            fontScale = sp.getFloat(KEY_FONT_SCALE, 1.0f).coerceIn(0.85f, 1.25f)
        )
    }

    fun save(settings: AppSettings) {
        sp.edit()
            .putString(KEY_SERVER_URL, settings.serverUrl.trim().trimEnd('/'))
            .putString(KEY_TOKEN, settings.token.trim())
            .putBoolean(KEY_VOICE_AUTO_SEND, settings.voiceAutoSend)
            .putBoolean(KEY_BG_SYNC, settings.backgroundSync)
            .putBoolean(KEY_SHOW_FAIRY_TASKS, settings.showFairyTasks)
            .putString(KEY_THEME, settings.themeMode)
            .putFloat(KEY_FONT_SCALE, settings.fontScale.coerceIn(0.85f, 1.25f))
            .apply()
    }

    companion object {
        private const val KEY_SERVER_URL = "server_url"
        private const val KEY_TOKEN = "token"
        private const val KEY_VOICE_AUTO_SEND = "voice_auto_send"
        private const val KEY_BG_SYNC = "bg_sync"
        private const val KEY_SHOW_FAIRY_TASKS = "show_fairy_tasks"
        private const val KEY_THEME = "theme_mode"
        private const val KEY_FONT_SCALE = "font_scale"
    }
}

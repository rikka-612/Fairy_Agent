package com.rikka.fairy

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.core.content.ContextCompat
import com.rikka.fairy.service.FairyEventBus
import com.rikka.fairy.ui.ChatScreen
import com.rikka.fairy.ui.ChatViewModel
import com.rikka.fairy.ui.theme.FairyTheme

class MainActivity : ComponentActivity() {
    private val viewModel: ChatViewModel by viewModels()

    private val notifPermissionLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { /* handled gracefully */ }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            val granted = ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.POST_NOTIFICATIONS
            ) == PackageManager.PERMISSION_GRANTED
            if (!granted) {
                notifPermissionLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
            }
        }

        setContent {
            val ui by viewModel.ui.collectAsState()
            val isDark = ui.settings.themeMode == "zzz" || ui.settings.themeMode == "dark"

            LaunchedEffect(isDark) {
                enableEdgeToEdge(
                    statusBarStyle = if (isDark) {
                        SystemBarStyle.dark(android.graphics.Color.TRANSPARENT)
                    } else {
                        SystemBarStyle.light(
                            android.graphics.Color.TRANSPARENT,
                            android.graphics.Color.TRANSPARENT
                        )
                    },
                    navigationBarStyle = if (isDark) {
                        SystemBarStyle.dark(android.graphics.Color.TRANSPARENT)
                    } else {
                        SystemBarStyle.light(
                            android.graphics.Color.TRANSPARENT,
                            android.graphics.Color.TRANSPARENT
                        )
                    }
                )
            }

            FairyTheme(
                themeMode = ui.settings.themeMode,
                fontScale = ui.settings.fontScale
            ) {
                ChatScreen(viewModel = viewModel)
            }
        }
    }

    override fun onResume() {
        super.onResume()
        FairyEventBus.isAppForeground = true
        viewModel.setForeground(true)
        viewModel.refreshAll(silent = true)
    }

    override fun onPause() {
        super.onPause()
        FairyEventBus.isAppForeground = false
        viewModel.setForeground(false)
    }
}

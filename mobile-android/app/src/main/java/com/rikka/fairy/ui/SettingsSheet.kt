package com.rikka.fairy.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material.icons.rounded.ErrorOutline
import androidx.compose.material.icons.rounded.Visibility
import androidx.compose.material.icons.rounded.VisibilityOff
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Switch
import androidx.compose.material3.SwitchDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.rikka.fairy.data.AppSettings
import com.rikka.fairy.ui.theme.LocalFairyPalette
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsSheet(
    settings: AppSettings,
    onDismiss: () -> Unit,
    onSaveConnection: (AppSettings) -> Unit,
    onInstantChange: ((AppSettings) -> AppSettings) -> Unit,
    onTestConnection: suspend (AppSettings) -> Result<String>
) {
    val palette = LocalFairyPalette.current
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    val scope = rememberCoroutineScope()

    var serverUrl by remember(settings.serverUrl) { mutableStateOf(settings.serverUrl) }
    var token by remember(settings.token) { mutableStateOf(settings.token) }
    var showToken by remember { mutableStateOf(false) }

    var testing by remember { mutableStateOf(false) }
    var testResult by remember { mutableStateOf<Pair<Boolean, String>?>(null) }

    val fieldColors = OutlinedTextFieldDefaults.colors(
        focusedBorderColor = palette.accent,
        unfocusedBorderColor = palette.border,
        focusedTextColor = palette.ink,
        unfocusedTextColor = palette.ink,
        cursorColor = palette.accent,
        focusedContainerColor = palette.sidebar,
        unfocusedContainerColor = palette.sidebar
    )

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
        containerColor = palette.canvas,
        contentColor = palette.ink,
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp)
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 22.dp)
                .navigationBarsPadding()
                .padding(bottom = 26.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp)
        ) {
            Text(
                text = "Settings",
                style = MaterialTheme.typography.headlineSmall.copy(color = palette.ink)
            )

            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    text = "Server URL",
                    style = MaterialTheme.typography.labelMedium.copy(color = palette.inkSecondary)
                )
                OutlinedTextField(
                    value = serverUrl,
                    onValueChange = {
                        serverUrl = it
                        testResult = null
                    },
                    placeholder = { Text("http://100.82.60.92:18731", color = palette.inkTertiary) },
                    singleLine = true,
                    shape = RoundedCornerShape(14.dp),
                    colors = fieldColors,
                    modifier = Modifier.fillMaxWidth()
                )

                Text(
                    text = "Pairing token",
                    style = MaterialTheme.typography.labelMedium.copy(color = palette.inkSecondary),
                    modifier = Modifier.padding(top = 4.dp)
                )
                OutlinedTextField(
                    value = token,
                    onValueChange = {
                        token = it
                        testResult = null
                    },
                    placeholder = { Text("Enter pairing token", color = palette.inkTertiary) },
                    singleLine = true,
                    visualTransformation = if (showToken) VisualTransformation.None else PasswordVisualTransformation(),
                    trailingIcon = {
                        IconButton(onClick = { showToken = !showToken }) {
                            Icon(
                                imageVector = if (showToken) Icons.Rounded.VisibilityOff else Icons.Rounded.Visibility,
                                contentDescription = "Toggle token visibility",
                                tint = palette.inkSecondary
                            )
                        }
                    },
                    shape = RoundedCornerShape(14.dp),
                    colors = fieldColors,
                    modifier = Modifier.fillMaxWidth()
                )
            }

            AnimatedVisibility(
                visible = testResult != null,
                enter = fadeIn() + expandVertically(),
                exit = fadeOut() + shrinkVertically()
            ) {
                testResult?.let { (ok, msg) ->
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clip(RoundedCornerShape(12.dp))
                            .background(if (ok) palette.success.copy(alpha = 0.12f) else palette.error.copy(alpha = 0.12f))
                            .padding(horizontal = 14.dp, vertical = 10.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Icon(
                            imageVector = if (ok) Icons.Rounded.CheckCircle else Icons.Rounded.ErrorOutline,
                            contentDescription = null,
                            tint = if (ok) palette.success else palette.error,
                            modifier = Modifier.size(18.dp)
                        )
                        Text(
                            text = msg,
                            style = MaterialTheme.typography.bodyMedium.copy(
                                color = if (ok) palette.success else palette.error
                            )
                        )
                    }
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp)
            ) {
                OutlinedButton(
                    onClick = {
                        val candidate = settings.copy(
                            serverUrl = serverUrl.trim().trimEnd('/'),
                            token = token.trim()
                        )
                        testing = true
                        testResult = null
                        scope.launch {
                            val res = onTestConnection(candidate)
                            testing = false
                            testResult = res.fold(
                                onSuccess = { true to "Connected · $it" },
                                onFailure = { false to (it.message ?: "Connection failed") }
                            )
                        }
                    },
                    enabled = !testing && serverUrl.isNotBlank(),
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier.weight(1f).height(44.dp)
                ) {
                    if (testing) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(16.dp),
                            strokeWidth = 2.dp,
                            color = palette.accent
                        )
                    } else {
                        Text("Test connection", color = palette.ink)
                    }
                }

                Button(
                    onClick = {
                        onSaveConnection(
                            settings.copy(
                                serverUrl = serverUrl.trim().trimEnd('/'),
                                token = token.trim()
                            )
                        )
                        onDismiss()
                    },
                    colors = ButtonDefaults.buttonColors(
                        containerColor = palette.sendBtnBg,
                        contentColor = palette.sendBtnFg
                    ),
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier.weight(1f).height(44.dp)
                ) {
                    Text("Save", fontWeight = FontWeight.Medium)
                }
            }

            // Instant toggles (apply immediately without needing Save)
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .clip(RoundedCornerShape(18.dp))
                    .background(palette.sidebar)
                    .border(palette.cardBorderWidth, palette.border, RoundedCornerShape(18.dp))
                    .padding(horizontal = 16.dp, vertical = 4.dp)
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth().height(50.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween
                ) {
                    Text(
                        text = "Send voice message directly",
                        style = MaterialTheme.typography.bodyMedium.copy(color = palette.ink)
                    )
                    Switch(
                        checked = settings.voiceAutoSend,
                        onCheckedChange = { checked ->
                            onInstantChange { it.copy(voiceAutoSend = checked) }
                        },
                        colors = SwitchDefaults.colors(
                            checkedThumbColor = if (palette.isDark) Color(0xFF0A0A0B) else Color.White,
                            checkedTrackColor = palette.sendBtnBg,
                            uncheckedThumbColor = palette.inkSecondary,
                            uncheckedTrackColor = palette.surface,
                            uncheckedBorderColor = palette.border
                        )
                    )
                }
                Box(Modifier.fillMaxWidth().height(1.dp).background(palette.divider))
                Row(
                    modifier = Modifier.fillMaxWidth().height(50.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween
                ) {
                    Text(
                        text = "Background notifications",
                        style = MaterialTheme.typography.bodyMedium.copy(color = palette.ink)
                    )
                    Switch(
                        checked = settings.backgroundSync,
                        onCheckedChange = { checked ->
                            onInstantChange { it.copy(backgroundSync = checked) }
                        },
                        colors = SwitchDefaults.colors(
                            checkedThumbColor = if (palette.isDark) Color(0xFF0A0A0B) else Color.White,
                            checkedTrackColor = palette.sendBtnBg,
                            uncheckedThumbColor = palette.inkSecondary,
                            uncheckedTrackColor = palette.surface,
                            uncheckedBorderColor = palette.border
                        )
                    )
                }
                Box(Modifier.fillMaxWidth().height(1.dp).background(palette.divider))
                Row(
                    modifier = Modifier.fillMaxWidth().height(50.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween
                ) {
                    Text(
                        text = "Show Fairy's conversations",
                        style = MaterialTheme.typography.bodyMedium.copy(color = palette.ink)
                    )
                    Switch(
                        checked = settings.showFairyTasks,
                        onCheckedChange = { checked ->
                            onInstantChange { it.copy(showFairyTasks = checked) }
                        },
                        colors = SwitchDefaults.colors(
                            checkedThumbColor = if (palette.isDark) Color(0xFF0A0A0B) else Color.White,
                            checkedTrackColor = palette.sendBtnBg,
                            uncheckedThumbColor = palette.inkSecondary,
                            uncheckedTrackColor = palette.surface,
                            uncheckedBorderColor = palette.border
                        )
                    )
                }
            }

            // Font Size Slider (instant live scaling across chat & sidebar)
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    Text(
                        text = "Font size",
                        style = MaterialTheme.typography.labelMedium.copy(color = palette.inkSecondary)
                    )
                    Text(
                        text = "${(settings.fontScale * 100).roundToInt()}%",
                        style = MaterialTheme.typography.labelMedium.copy(color = palette.ink)
                    )
                }
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    Text("A", fontSize = 12.sp, color = palette.inkTertiary)
                    Slider(
                        value = settings.fontScale,
                        onValueChange = { raw ->
                            val snapped = (raw * 20f).roundToInt() / 20f
                            onInstantChange { it.copy(fontScale = snapped.coerceIn(0.85f, 1.25f)) }
                        },
                        valueRange = 0.85f..1.25f,
                        steps = 7,
                        thumb = {
                            Box(
                                modifier = Modifier
                                    .size(20.dp)
                                    .clip(CircleShape)
                                    .background(palette.sendBtnBg)
                                    .border(2.dp, palette.canvas, CircleShape)
                            )
                        },
                        track = { sliderState ->
                            val fraction = ((sliderState.value - 0.85f) / 0.40f).coerceIn(0f, 1f)
                            Box(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(5.dp)
                                    .clip(CircleShape)
                                    .background(palette.surface)
                            ) {
                                Box(
                                    modifier = Modifier
                                        .fillMaxWidth(fraction)
                                        .height(5.dp)
                                        .clip(CircleShape)
                                        .background(palette.sendBtnBg)
                                )
                            }
                        },
                        modifier = Modifier.weight(1f)
                    )
                    Text("A", fontSize = 18.sp, fontWeight = FontWeight.Medium, color = palette.inkSecondary)
                }
            }

            // Appearance: Light vs Dark (ZZZ) — applies IMMEDIATELY on tap!
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    text = "Appearance",
                    style = MaterialTheme.typography.labelMedium.copy(color = palette.inkSecondary)
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    val isLight = settings.themeMode != "zzz"
                    Row(
                        modifier = Modifier
                            .weight(1f)
                            .height(44.dp)
                            .clip(RoundedCornerShape(14.dp))
                            .background(if (isLight) palette.accentSoft else palette.sidebar)
                            .border(
                                width = if (isLight) 1.5.dp else palette.cardBorderWidth,
                                color = if (isLight) palette.accent else palette.border,
                                shape = RoundedCornerShape(14.dp)
                            )
                            .clickable { onInstantChange { it.copy(themeMode = "light") } },
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.Center
                    ) {
                        Box(
                            modifier = Modifier
                                .size(14.dp)
                                .clip(CircleShape)
                                .background(Color.White)
                                .border(1.dp, Color(0xFFD4D4D8), CircleShape)
                        )
                        Spacer(Modifier.width(8.dp))
                        Text(
                            text = "Light",
                            style = MaterialTheme.typography.bodyMedium.copy(
                                color = palette.ink,
                                fontWeight = FontWeight.Medium
                            )
                        )
                    }

                    Row(
                        modifier = Modifier
                            .weight(1f)
                            .height(44.dp)
                            .clip(RoundedCornerShape(14.dp))
                            .background(if (!isLight) palette.accentSoft else palette.sidebar)
                            .border(
                                width = if (!isLight) 1.5.dp else palette.cardBorderWidth,
                                color = if (!isLight) palette.accent else palette.border,
                                shape = RoundedCornerShape(14.dp)
                            )
                            .clickable { onInstantChange { it.copy(themeMode = "zzz") } },
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.Center
                    ) {
                        Box(
                            modifier = Modifier
                                .size(14.dp)
                                .clip(CircleShape)
                                .background(Color(0xFF1E1E22))
                                .border(2.dp, Color(0xFFFFE11A), CircleShape)
                        )
                        Spacer(Modifier.width(8.dp))
                        Text(
                            text = "Dark (ZZZ)",
                            style = MaterialTheme.typography.bodyMedium.copy(
                                color = if (!isLight) palette.accent else palette.ink,
                                fontWeight = FontWeight.Medium
                            )
                        )
                    }
                }
            }
        }
    }
}

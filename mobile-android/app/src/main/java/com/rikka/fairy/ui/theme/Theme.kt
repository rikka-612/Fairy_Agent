package com.rikka.fairy.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.remember
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import com.rikka.fairy.R

@Immutable
data class FairyPalette(
    val canvas: Color,
    val sidebar: Color,
    val surface: Color,
    val composer: Color,
    val userBubble: Color,
    val userBubbleInk: Color,
    val fairyBubble: Color,
    val fairyBubbleBorder: Color,
    val activePill: Color,
    val activePillInk: Color,
    val thinkingBlobs: Color,
    val border: Color,
    val divider: Color,
    val accent: Color,
    val accentSoft: Color,
    val accentPressed: Color,
    val sendBtnBg: Color,
    val sendBtnFg: Color,
    val ink: Color,
    val inkSecondary: Color,
    val inkTertiary: Color,
    val codeBg: Color,
    val codeBorder: Color,
    val highlight: Color,
    val success: Color,
    val error: Color,
    val cardBorderWidth: Dp,
    val isDark: Boolean
)

/** Clean white/gray palette: user bubbles and the thinking blobs share Fairy light blue. */
val LightFairyPalette = FairyPalette(
    canvas = Color(0xFFFFFFFF),
    sidebar = Color(0xFFF7F7F8),
    surface = Color(0xFFF2F2F4),
    composer = Color(0xFFFFFFFF),
    userBubble = Color(0xFF6ABCE2),
    userBubbleInk = Color(0xFF0A0A0B),
    fairyBubble = Color(0xFFF3F4F6),
    fairyBubbleBorder = Color(0xFFE7E8EC),
    activePill = Color(0xFFE6E6EA),
    activePillInk = Color(0xFF18181B),
    thinkingBlobs = Color(0xFF6ABCE2),
    border = Color(0xFFE5E5EB),
    divider = Color(0xFFEFEFF3),
    accent = Color(0xFF3045DC),
    accentSoft = Color(0xFFEEF1FF),
    accentPressed = Color(0xFF2537B8),
    sendBtnBg = Color(0xFF18181B),
    sendBtnFg = Color(0xFFFFFFFF),
    ink = Color(0xFF18181B),
    inkSecondary = Color(0xFF686872),
    inkTertiary = Color(0xFF9B9BA6),
    codeBg = Color(0xFFF4F4F7),
    codeBorder = Color(0xFFE5E5EB),
    highlight = Color(0xFFFFF2A8),
    success = Color(0xFF2E7D52),
    error = Color(0xFFDC3545),
    cardBorderWidth = 1.dp,
    isDark = false
)

/** Urban "proxy terminal" ZZZ Dark palette ported from theme-zzz.css */
val ZzzDarkFairyPalette = FairyPalette(
    canvas = Color(0xFF161619),
    sidebar = Color(0xFF1E1E22),
    surface = Color(0xFF2A2A2F),
    composer = Color(0xFF1E1E22),
    userBubble = Color(0xFFFFE11A),
    userBubbleInk = Color(0xFF0A0A0B),
    fairyBubble = Color(0xFF242429),
    fairyBubbleBorder = Color(0xFF0A0A0B),
    activePill = Color(0xFFFFE11A),
    activePillInk = Color(0xFF0A0A0B),
    thinkingBlobs = Color(0xFFFFA41B),
    border = Color(0xFF0A0A0B),
    divider = Color(0x14FFFFFF),
    accent = Color(0xFFFFE11A),
    accentSoft = Color(0x24FFE11A),
    accentPressed = Color(0xFFE6C800),
    sendBtnBg = Color(0xFFFFE11A),
    sendBtnFg = Color(0xFF0A0A0B),
    ink = Color(0xFFF6F6F2),
    inkSecondary = Color(0xFFB4B4BC),
    inkTertiary = Color(0xFF7A7A85),
    codeBg = Color(0xFF121215),
    codeBorder = Color(0xFF3A3A42),
    highlight = Color(0x61FFE11A),
    success = Color(0xFF9DFF3C),
    error = Color(0xFFFF4D63),
    cardBorderWidth = 2.dp,
    isDark = true
)

val LocalFairyPalette = staticCompositionLocalOf { LightFairyPalette }

val GoogleSansFamily = FontFamily(
    Font(R.font.google_sans, FontWeight.Normal),
    Font(R.font.google_sans, FontWeight.Medium),
    Font(R.font.google_sans, FontWeight.SemiBold),
    Font(R.font.google_sans, FontWeight.Bold),
    Font(R.font.google_sans_italic, FontWeight.Normal, FontStyle.Italic)
)

/**
 * Scales typography directly (without mutating LocalDensity), so ModalBottomSheet
 * stays rock-solid while dragging the Font size slider.
 */
private fun scaledTypography(scale: Float): Typography {
    val s = scale.coerceIn(0.85f, 1.25f)
    return Typography(
        displaySmall = TextStyle(
            fontFamily = GoogleSansFamily,
            fontWeight = FontWeight.Medium,
            fontSize = (24f * s).sp,
            lineHeight = (32f * s).sp,
            letterSpacing = (-0.3).sp
        ),
        headlineSmall = TextStyle(
            fontFamily = GoogleSansFamily,
            fontWeight = FontWeight.Medium,
            fontSize = (19f * s).sp,
            lineHeight = (26f * s).sp,
            letterSpacing = (-0.2).sp
        ),
        titleMedium = TextStyle(
            fontFamily = GoogleSansFamily,
            fontWeight = FontWeight.Medium,
            fontSize = (16f * s).sp,
            lineHeight = (22f * s).sp
        ),
        bodyLarge = TextStyle(
            fontFamily = GoogleSansFamily,
            fontWeight = FontWeight.Normal,
            fontSize = (15f * s).sp,
            lineHeight = (23f * s).sp
        ),
        bodyMedium = TextStyle(
            fontFamily = GoogleSansFamily,
            fontWeight = FontWeight.Normal,
            fontSize = (14f * s).sp,
            lineHeight = (20f * s).sp
        ),
        labelMedium = TextStyle(
            fontFamily = GoogleSansFamily,
            fontWeight = FontWeight.Medium,
            fontSize = (12.5f * s).sp,
            lineHeight = (16f * s).sp
        ),
        labelSmall = TextStyle(
            fontFamily = GoogleSansFamily,
            fontWeight = FontWeight.Normal,
            fontSize = (11.5f * s).sp,
            lineHeight = (15f * s).sp
        )
    )
}

@Composable
fun FairyTheme(
    themeMode: String = "light",
    fontScale: Float = 1.0f,
    content: @Composable () -> Unit
) {
    val isZzz = themeMode == "zzz" || themeMode == "dark"
    val palette = if (isZzz) ZzzDarkFairyPalette else LightFairyPalette
    val typography = remember(fontScale) { scaledTypography(fontScale) }

    val colorScheme = if (isZzz) {
        darkColorScheme(
            primary = palette.accent,
            onPrimary = palette.activePillInk,
            background = palette.canvas,
            onBackground = palette.ink,
            surface = palette.sidebar,
            onSurface = palette.ink,
            surfaceVariant = palette.surface,
            onSurfaceVariant = palette.inkSecondary,
            outline = palette.border,
            error = palette.error
        )
    } else {
        lightColorScheme(
            primary = palette.accent,
            onPrimary = Color.White,
            background = palette.canvas,
            onBackground = palette.ink,
            surface = palette.sidebar,
            onSurface = palette.ink,
            surfaceVariant = palette.surface,
            onSurfaceVariant = palette.inkSecondary,
            outline = palette.border,
            error = palette.error
        )
    }

    CompositionLocalProvider(LocalFairyPalette provides palette) {
        MaterialTheme(
            colorScheme = colorScheme,
            typography = typography,
            content = content
        )
    }
}

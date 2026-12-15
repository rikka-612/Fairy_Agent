package com.rikka.fairy.ui

import android.annotation.SuppressLint
import android.graphics.Color as AndroidColor
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.compose.animation.AnimatedContent
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Check
import androidx.compose.material.icons.rounded.CheckBox
import androidx.compose.material.icons.rounded.CheckBoxOutlineBlank
import androidx.compose.material.icons.rounded.ContentCopy
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import com.rikka.fairy.ui.theme.FairyPalette
import com.rikka.fairy.ui.theme.LocalFairyPalette
import kotlinx.coroutines.delay
import org.json.JSONObject

private sealed class MdBlock {
    data class Code(val lang: String, val content: String) : MdBlock()
    data class Heading(val level: Int, val text: String) : MdBlock()
    data class Quote(val text: String) : MdBlock()
    data class Bullet(val indent: Int, val marker: String, val text: String, val checked: Boolean? = null) : MdBlock()
    data class Table(val headers: List<String>, val rows: List<List<String>>) : MdBlock()
    data class MathBlock(val expr: String) : MdBlock()
    data object Rule : MdBlock()
    data class Paragraph(val text: String) : MdBlock()
}

private val TABLE_SEP_REGEX = Regex("^\\s*\\|?(\\s*:?-{3,}:?\\s*\\|)+(\\s*:?-{3,}:?\\s*\\|?)?\\s*$")
private val RULE_REGEX = Regex("^\\s*([-*_])(\\s*\\1){2,}\\s*$")
private val HEADING_REGEX = Regex("^\\s*(#{1,6})\\s+(.*)$")
private val TASK_REGEX = Regex("^(\\s*)[-*+]\\s+\\[([ xX])]\\s+(.*)$")
private val BULLET_REGEX = Regex("^(\\s*)([-*+•]|\\d+[.)])\\s+(.*)$")

private fun splitTableRow(line: String): List<String> {
    var s = line.trim()
    if (s.startsWith("|")) s = s.substring(1)
    if (s.endsWith("|")) s = s.substring(0, s.length - 1)
    return s.split("|").map { it.trim() }
}

private fun parseBlocks(raw: String): List<MdBlock> {
    val lines = raw.replace("\r\n", "\n").split("\n")
    val out = mutableListOf<MdBlock>()
    var i = 0
    while (i < lines.size) {
        val line = lines[i]
        val trimmed = line.trim()

        if (trimmed.isEmpty()) {
            i++
            continue
        }

        // Fenced code block (``` or ~~~)
        if (trimmed.startsWith("```") || trimmed.startsWith("~~~")) {
            val fence = trimmed.substring(0, 3)
            val lang = trimmed.substring(3).trim()
            val sb = StringBuilder()
            i++
            while (i < lines.size && !lines[i].trimStart().startsWith(fence)) {
                if (sb.isNotEmpty()) sb.append('\n')
                sb.append(lines[i])
                i++
            }
            if (i < lines.size) i++
            out.add(MdBlock.Code(lang, sb.toString()))
            continue
        }

        // Raw inline <svg ...>...</svg> block (even without ``` fence)
        if (trimmed.startsWith("<svg", ignoreCase = true)) {
            val sb = StringBuilder(line)
            if (!trimmed.contains("</svg>", ignoreCase = true)) {
                i++
                while (i < lines.size) {
                    sb.append('\n').append(lines[i])
                    if (lines[i].contains("</svg>", ignoreCase = true)) {
                        i++
                        break
                    }
                    i++
                }
            } else {
                i++
            }
            out.add(MdBlock.Code("svg", sb.toString()))
            continue
        }

        // Display math block $$ ... $$
        if (trimmed.startsWith("$$")) {
            val rest = trimmed.removePrefix("$$")
            if (rest.endsWith("$$") && rest.length >= 2) {
                out.add(MdBlock.MathBlock(rest.removeSuffix("$$").trim()))
                i++
                continue
            }
            val sb = StringBuilder(rest)
            i++
            while (i < lines.size) {
                val l = lines[i]
                if (l.trim().endsWith("$$")) {
                    if (sb.isNotEmpty()) sb.append('\n')
                    sb.append(l.trim().removeSuffix("$$"))
                    i++
                    break
                }
                if (sb.isNotEmpty()) sb.append('\n')
                sb.append(l)
                i++
            }
            out.add(MdBlock.MathBlock(sb.toString().trim()))
            continue
        }

        // Horizontal rule
        if (RULE_REGEX.matches(line)) {
            out.add(MdBlock.Rule)
            i++
            continue
        }

        // Heading (# .. ######)
        val hMatch = HEADING_REGEX.find(line)
        if (hMatch != null) {
            out.add(MdBlock.Heading(hMatch.groupValues[1].length, hMatch.groupValues[2].trim()))
            i++
            continue
        }

        // GFM Table (header row + separator row)
        if (line.contains("|") && i + 1 < lines.size && TABLE_SEP_REGEX.matches(lines[i + 1])) {
            val headers = splitTableRow(line)
            i += 2
            val rows = mutableListOf<List<String>>()
            while (i < lines.size && lines[i].contains("|") && lines[i].trim().isNotEmpty()) {
                rows.add(splitTableRow(lines[i]))
                i++
            }
            out.add(MdBlock.Table(headers, rows))
            continue
        }

        // Blockquote
        if (trimmed.startsWith(">")) {
            val sb = StringBuilder(trimmed.removePrefix(">").trimStart())
            i++
            while (i < lines.size && lines[i].trimStart().startsWith(">")) {
                sb.append('\n').append(lines[i].trimStart().removePrefix(">").trimStart())
                i++
            }
            out.add(MdBlock.Quote(sb.toString()))
            continue
        }

        // Task checkbox list item (- [x] / - [ ])
        val taskMatch = TASK_REGEX.find(line)
        if (taskMatch != null) {
            val indent = (taskMatch.groupValues[1].length / 2).coerceAtMost(3)
            val checked = taskMatch.groupValues[2].equals("x", ignoreCase = true)
            out.add(MdBlock.Bullet(indent, "", taskMatch.groupValues[3], checked = checked))
            i++
            continue
        }

        // Bullet or numbered list item
        val bMatch = BULLET_REGEX.find(line)
        if (bMatch != null) {
            val indent = (bMatch.groupValues[1].length / 2).coerceAtMost(3)
            val rawMarker = bMatch.groupValues[2]
            val marker = if (rawMarker in setOf("-", "*", "+", "•")) "•" else rawMarker
            out.add(MdBlock.Bullet(indent, marker, bMatch.groupValues[3]))
            i++
            continue
        }

        // Paragraph (group consecutive plain lines)
        val sb = StringBuilder(line)
        i++
        while (i < lines.size) {
            val next = lines[i]
            val nt = next.trim()
            if (nt.isEmpty() || nt.startsWith("```") || nt.startsWith("~~~") || nt.startsWith("$$") ||
                RULE_REGEX.matches(next) || HEADING_REGEX.matches(next) || nt.startsWith(">") ||
                TASK_REGEX.matches(next) || BULLET_REGEX.matches(next) ||
                (next.contains("|") && i + 1 < lines.size && TABLE_SEP_REGEX.matches(lines[i + 1]))
            ) {
                break
            }
            sb.append('\n').append(next)
            i++
        }
        out.add(MdBlock.Paragraph(sb.toString()))
    }
    return out
}

@Composable
fun MarkdownText(
    markdown: String,
    highlightQuery: String = "",
    modifier: Modifier = Modifier
) {
    val palette = LocalFairyPalette.current
    val blocks = remember(markdown) { parseBlocks(markdown) }

    Column(modifier = modifier, verticalArrangement = Arrangement.spacedBy(8.dp)) {
        blocks.forEach { block ->
            when (block) {
                is MdBlock.Heading -> {
                    val base = MaterialTheme.typography.bodyLarge
                    val scale = when (block.level) {
                        1 -> 1.32f
                        2 -> 1.18f
                        3 -> 1.08f
                        else -> 1.0f
                    }
                    Text(
                        text = formatInline(block.text, highlightQuery, palette),
                        style = base.copy(
                            fontSize = (base.fontSize.value * scale).sp,
                            lineHeight = (base.lineHeight.value * scale).sp,
                            fontWeight = FontWeight.SemiBold,
                            color = palette.ink
                        ),
                        modifier = Modifier.padding(top = if (block.level <= 2) 4.dp else 2.dp)
                    )
                }

                is MdBlock.Rule -> {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 4.dp)
                            .height(1.dp)
                            .background(palette.divider)
                    )
                }

                is MdBlock.Quote -> {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(IntrinsicSize.Min)
                            .padding(vertical = 2.dp)
                    ) {
                        Box(
                            modifier = Modifier
                                .width(3.dp)
                                .height(22.dp)
                                .clip(RoundedCornerShape(2.dp))
                                .background(palette.accent.copy(alpha = 0.7f))
                        )
                        Spacer(Modifier.width(10.dp))
                        Text(
                            text = formatInline(block.text, highlightQuery, palette),
                            style = MaterialTheme.typography.bodyLarge.copy(
                                color = palette.inkSecondary,
                                fontStyle = FontStyle.Italic
                            ),
                            modifier = Modifier.weight(1f)
                        )
                    }
                }

                is MdBlock.Bullet -> {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(start = (block.indent * 14).dp),
                        verticalAlignment = Alignment.Top
                    ) {
                        if (block.checked != null) {
                            Icon(
                                imageVector = if (block.checked) Icons.Rounded.CheckBox else Icons.Rounded.CheckBoxOutlineBlank,
                                contentDescription = null,
                                tint = if (block.checked) palette.accent else palette.inkTertiary,
                                modifier = Modifier
                                    .padding(top = 2.dp, end = 6.dp)
                                    .size(18.dp)
                            )
                        } else {
                            Text(
                                text = block.marker,
                                style = MaterialTheme.typography.bodyLarge.copy(
                                    color = palette.inkSecondary,
                                    fontWeight = FontWeight.Medium
                                ),
                                modifier = Modifier.width(if (block.marker == "•") 16.dp else 26.dp)
                            )
                        }
                        Text(
                            text = formatInline(block.text, highlightQuery, palette),
                            style = MaterialTheme.typography.bodyLarge.copy(
                                color = if (block.checked == true) palette.inkSecondary else palette.ink,
                                textDecoration = if (block.checked == true) TextDecoration.LineThrough else TextDecoration.None
                            ),
                            modifier = Modifier.weight(1f)
                        )
                    }
                }

                is MdBlock.Table -> {
                    MarkdownTableCard(block.headers, block.rows, highlightQuery, palette)
                }

                is MdBlock.MathBlock -> {
                    KatexMathBlock(expr = block.expr, palette = palette)
                }

                is MdBlock.Code -> {
                    when (block.lang.lowercase()) {
                        "checklist" -> ChecklistCard(block.content, palette)
                        "draft" -> DraftCard(block.content, palette)
                        "svg", "figure" -> SvgFigureCard(block.content, palette)
                        "plot" -> PlotFigureCard(block.content, palette)
                        else -> {
                            if (block.content.trimStart().startsWith("<svg", ignoreCase = true)) {
                                SvgFigureCard(block.content, palette)
                            } else {
                                CodeBlockCard(lang = block.lang, code = block.content)
                            }
                        }
                    }
                }

                is MdBlock.Paragraph -> {
                    Text(
                        text = formatInline(block.text, highlightQuery, palette),
                        style = MaterialTheme.typography.bodyLarge.copy(color = palette.ink)
                    )
                }
            }
        }
    }
}

@Composable
private fun MarkdownTableCard(
    headers: List<String>,
    rows: List<List<String>>,
    highlightQuery: String,
    palette: FairyPalette
) {
    val colCount = maxOf(headers.size, rows.maxOfOrNull { it.size } ?: 0).coerceAtLeast(1)
    // Compute uniform width per column so header and every row align cleanly
    val colWidths = remember(headers, rows, colCount) {
        (0 until colCount).map { c ->
            val maxLen = maxOf(
                headers.getOrElse(c) { "" }.length,
                rows.maxOfOrNull { it.getOrElse(c) { "" }.length } ?: 0
            )
            (maxLen * 9 + 28).coerceIn(92, 210).dp
        }
    }
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .border(1.dp, palette.codeBorder, RoundedCornerShape(12.dp))
            .horizontalScroll(rememberScrollState())
    ) {
        Column(modifier = Modifier.width(IntrinsicSize.Max)) {
            // Header row
            Row(modifier = Modifier.fillMaxWidth().background(palette.codeBg)) {
                for (c in 0 until colCount) {
                    val cell = headers.getOrElse(c) { "" }
                    Box(
                        modifier = Modifier
                            .width(colWidths[c])
                            .padding(horizontal = 10.dp, vertical = 8.dp)
                    ) {
                        Text(
                            text = formatInline(cell, highlightQuery, palette),
                            style = MaterialTheme.typography.labelMedium.copy(
                                color = palette.ink,
                                fontWeight = FontWeight.SemiBold
                            )
                        )
                    }
                }
            }
            Box(Modifier.fillMaxWidth().height(1.dp).background(palette.codeBorder))
            // Data rows
            rows.forEachIndexed { rIdx, row ->
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .background(
                            if (rIdx % 2 == 1) palette.codeBg.copy(alpha = 0.45f) else Color.Transparent
                        )
                ) {
                    for (c in 0 until colCount) {
                        val cell = row.getOrElse(c) { "" }
                        Box(
                            modifier = Modifier
                                .width(colWidths[c])
                                .padding(horizontal = 10.dp, vertical = 7.dp)
                        ) {
                            Text(
                                text = formatInline(cell, highlightQuery, palette),
                                style = MaterialTheme.typography.bodyMedium.copy(color = palette.ink)
                            )
                        }
                    }
                }
                if (rIdx < rows.lastIndex) {
                    Box(Modifier.fillMaxWidth().height(0.5.dp).background(palette.divider))
                }
            }
        }
    }
}

@Composable
private fun ChecklistCard(rawJson: String, palette: FairyPalette) {
    val parsed = remember(rawJson) { runCatching { JSONObject(rawJson) }.getOrNull() }
    if (parsed == null) {
        CodeBlockCard("checklist", rawJson)
        return
    }
    val title = parsed.optString("title", "Checklist")
    val arr = parsed.optJSONArray("items")
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(palette.codeBg)
            .border(1.dp, palette.codeBorder, RoundedCornerShape(14.dp))
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp)
    ) {
        Text(text = title, style = MaterialTheme.typography.titleMedium.copy(color = palette.ink))
        if (arr != null) {
            for (i in 0 until arr.length()) {
                val item = arr.optJSONObject(i) ?: continue
                val done = item.optBoolean("done", false)
                val text = item.optString("text", "")
                Row(verticalAlignment = Alignment.Top) {
                    Icon(
                        imageVector = if (done) Icons.Rounded.CheckBox else Icons.Rounded.CheckBoxOutlineBlank,
                        contentDescription = null,
                        tint = if (done) palette.accent else palette.inkTertiary,
                        modifier = Modifier.padding(top = 2.dp, end = 6.dp).size(17.dp)
                    )
                    Text(
                        text = text,
                        style = MaterialTheme.typography.bodyMedium.copy(
                            color = if (done) palette.inkSecondary else palette.ink,
                            textDecoration = if (done) TextDecoration.LineThrough else TextDecoration.None
                        )
                    )
                }
            }
        }
    }
}

@Composable
private fun DraftCard(rawJson: String, palette: FairyPalette) {
    val parsed = remember(rawJson) { runCatching { JSONObject(rawJson) }.getOrNull() }
    if (parsed == null) {
        CodeBlockCard("draft", rawJson)
        return
    }
    val clipboard = LocalClipboardManager.current
    var copied by remember { mutableStateOf(false) }
    LaunchedEffect(copied) {
        if (copied) {
            delay(1500)
            copied = false
        }
    }
    val title = parsed.optString("title", "Draft")
    val body = parsed.optString("body", "")
    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(palette.codeBg)
            .border(1.dp, palette.codeBorder, RoundedCornerShape(14.dp))
            .padding(12.dp),
        verticalArrangement = Arrangement.spacedBy(6.dp)
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(text = title, style = MaterialTheme.typography.titleMedium.copy(color = palette.ink))
            Text(
                text = if (copied) "Copied" else "Copy",
                style = MaterialTheme.typography.labelSmall.copy(color = palette.accent),
                modifier = Modifier.clickable {
                    clipboard.setText(AnnotatedString(body))
                    copied = true
                }
            )
        }
        Text(text = body, style = MaterialTheme.typography.bodyMedium.copy(color = palette.ink))
    }
}

private fun desktopSvgCssVars(isDark: Boolean): String = if (isDark) {
    """
    :root {
      color-scheme: dark;
      --fg: #f6f6f2;
      --fg-2: #b4b4bc;
      --fg-3: #7a7a85;
      --ink: #0a0a0b;
      --line: rgba(255, 255, 255, 0.14);
      --hairline: rgba(255, 255, 255, 0.12);
      --accent: #ffe11a;
      --accent-2: #e6c800;
      --figure-paper: #1c1c20;
      --panel: #2a2a2f;
      --panel-2: #1e1e22;
      --chart-1: #ffe11a;
      --chart-2: #ff7a1a;
      --chart-3: #9dff3c;
      --chart-4: #2ee0ff;
      --chart-5: #b48cff;
      --chart-6: #ff3b5c;
    }
    """.trimIndent()
} else {
    """
    :root {
      color-scheme: light;
      --fg: #1d1d1f;
      --fg-2: #6e6e73;
      --fg-3: #a1a1a6;
      --ink: #1d1d1f;
      --line: rgba(0, 0, 0, 0.12);
      --hairline: rgba(0, 0, 0, 0.09);
      --accent: #3a56f0;
      --accent-2: #2f45d6;
      --figure-paper: #fafafa;
      --panel: #f4f4f7;
      --panel-2: #ffffff;
      --chart-1: #3a56f0;
      --chart-2: #e5484d;
      --chart-3: #1f9d55;
      --chart-4: #d97706;
      --chart-5: #8b5cf6;
      --chart-6: #0891b2;
    }
    """.trimIndent()
}

@SuppressLint("SetJavaScriptEnabled")
@Composable
private fun KatexMathBlock(expr: String, palette: FairyPalette) {
    val bgHex = if (palette.isDark) "#121215" else "#f4f4f7"
    val fgHex = if (palette.isDark) "#f6f6f2" else "#18181b"
    var heightDp by remember(expr) { mutableIntStateOf(54) }
    val escaped = remember(expr) { JSONObject.quote(expr) }
    val html = remember(escaped, palette.isDark) {
        """
        <!DOCTYPE html>
        <html><head>
          <meta name="viewport" content="width=device-width, initial-scale=1.0">
          <link rel="stylesheet" href="katex.min.css">
          <script src="katex.min.js"></script>
          <style>
            html, body { margin: 0; padding: 0; background: $bgHex; color: $fgHex; overflow-x: auto; overflow-y: hidden; }
            #m { padding: 10px 12px; display: flex; justify-content: center; min-width: min-content; }
            .katex-display { margin: 0 !important; }
            .katex { font-size: 1.05em; color: $fgHex; }
          </style>
        </head>
        <body>
          <div id="m"></div>
          <script>
            try {
              katex.render($escaped, document.getElementById('m'), { displayMode: true, throwOnError: false });
            } catch (e) {
              document.getElementById('m').innerText = $escaped;
            }
            setTimeout(() => {
              const h = Math.ceil(document.getElementById('m').scrollHeight);
              if (window.AndroidSize && h > 0) window.AndroidSize.onHeight(h);
            }, 40);
          </script>
        </body></html>
        """.trimIndent()
    }

    Box(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .background(palette.codeBg)
            .border(1.dp, palette.codeBorder, RoundedCornerShape(12.dp))
    ) {
        AndroidView(
            factory = { ctx ->
                WebView(ctx).apply {
                    setBackgroundColor(AndroidColor.TRANSPARENT)
                    settings.javaScriptEnabled = true
                    settings.allowFileAccess = true
                    isVerticalScrollBarEnabled = false
                    addJavascriptInterface(object {
                        @JavascriptInterface
                        fun onHeight(h: Int) {
                            post { heightDp = h.coerceIn(38, 260) }
                        }
                    }, "AndroidSize")
                }
            },
            update = { webView ->
                webView.loadDataWithBaseURL(
                    "file:///android_asset/katex/",
                    html,
                    "text/html",
                    "utf-8",
                    null
                )
            },
            modifier = Modifier.fillMaxWidth().height(heightDp.dp)
        )
    }
}

@SuppressLint("SetJavaScriptEnabled")
@Composable
private fun SvgFigureCard(svgMarkup: String, palette: FairyPalette) {
    val bgHex = if (palette.isDark) "#1c1c20" else "#fafafa"
    val fgHex = if (palette.isDark) "#f6f6f2" else "#1d1d1f"
    var heightDp by remember(svgMarkup) { mutableIntStateOf(210) }
    val vars = remember(palette.isDark) { desktopSvgCssVars(palette.isDark) }
    val figCss = remember(palette.isDark) {
        val ramps = if (palette.isDark) {
            """
            .fig { --fig-line: rgba(235, 235, 245, 0.52); --fig-box: rgba(255, 255, 255, 0.05); --fig-box-line: rgba(235, 235, 245, 0.28); --fig-t2: var(--fg-2); }
            .fig .c-purple { --f: #3C3489; --s: #AFA9EC; --t1: #CECBF6; --t2: #AFA9EC; }
            .fig .c-teal   { --f: #085041; --s: #5DCAA5; --t1: #9FE1CB; --t2: #5DCAA5; }
            .fig .c-coral  { --f: #712B13; --s: #F0997B; --t1: #F5C4B3; --t2: #F0997B; }
            .fig .c-pink   { --f: #72243E; --s: #ED93B1; --t1: #F4C0D1; --t2: #ED93B1; }
            .fig .c-gray   { --f: #444441; --s: #B4B2A9; --t1: #D3D1C7; --t2: #B4B2A9; }
            .fig .c-blue   { --f: #0C447C; --s: #85B7EB; --t1: #B5D4F4; --t2: #85B7EB; }
            .fig .c-green  { --f: #27500A; --s: #97C459; --t1: #C0DD97; --t2: #97C459; }
            .fig .c-amber  { --f: #633806; --s: #EF9F27; --t1: #FAC775; --t2: #EF9F27; }
            .fig .c-red    { --f: #791F1F; --s: #F09595; --t1: #F7C1C1; --t2: #F09595; }
            """.trimIndent()
        } else {
            """
            .fig { --fig-line: rgba(60, 60, 67, 0.55); --fig-box: rgba(255, 255, 255, 0.78); --fig-box-line: rgba(60, 60, 67, 0.32); --fig-t2: var(--fg-2); }
            .fig .c-purple { --f: #EEEDFE; --s: #534AB7; --t1: #3C3489; --t2: #534AB7; }
            .fig .c-teal   { --f: #E1F5EE; --s: #0F6E56; --t1: #085041; --t2: #0F6E56; }
            .fig .c-coral  { --f: #FAECE7; --s: #993C1D; --t1: #712B13; --t2: #993C1D; }
            .fig .c-pink   { --f: #FBEAF0; --s: #993556; --t1: #72243E; --t2: #993556; }
            .fig .c-gray   { --f: #F1EFE8; --s: #5F5E5A; --t1: #444441; --t2: #5F5E5A; }
            .fig .c-blue   { --f: #E6F1FB; --s: #185FA5; --t1: #0C447C; --t2: #185FA5; }
            .fig .c-green  { --f: #EAF3DE; --s: #3B6D11; --t1: #27500A; --t2: #3B6D11; }
            .fig .c-amber  { --f: #FAEEDA; --s: #854F0B; --t1: #633806; --t2: #854F0B; }
            .fig .c-red    { --f: #FCEBEB; --s: #A32D2D; --t1: #791F1F; --t2: #A32D2D; }
            """.trimIndent()
        }
        """
        $ramps
        .fig text { font-family: -apple-system, BlinkMacSystemFont, sans-serif; }
        .fig text:not([fill]):not([class]) { fill: var(--fg); }
        .fig .t { font-size: 14px; font-weight: 400; fill: var(--fg); }
        .fig .th { font-size: 14px; font-weight: 600; fill: var(--fg); }
        .fig .ts { font-size: 12px; font-weight: 400; fill: var(--fig-t2); }
        .fig .box { fill: var(--fig-box); stroke: var(--fig-box-line); stroke-width: 0.75; }
        .fig .arr { fill: none; stroke: var(--fig-line); stroke-width: 1.4; stroke-linecap: round; stroke-linejoin: round; }
        .fig .leader { fill: none; stroke: var(--fig-line); stroke-width: 0.75; stroke-dasharray: 3 3; }
        .fig .arrowhead { stroke: var(--fig-line); stroke: context-stroke; }
        .fig :is(rect, circle, ellipse, polygon, path):is([class~="c-gray"], [class~="c-blue"], [class~="c-teal"], [class~="c-green"], [class~="c-amber"], [class~="c-coral"], [class~="c-pink"], [class~="c-purple"], [class~="c-red"]),
        .fig g[class*="c-"] > :is(rect, circle, ellipse, polygon, path:not(.arr):not(.leader)) {
          fill: var(--f);
          stroke: var(--s);
          stroke-width: 0.75;
        }
        .fig g[class*="c-"] > :is(.t, .th) { fill: var(--t1); }
        .fig g[class*="c-"] > .ts { fill: var(--t2); }
        .fig g[class*="c-"] > text:not([class]):not([fill]) { fill: var(--t1); }
        """.trimIndent()
    }
    val html = remember(svgMarkup, palette.isDark) {
        """
        <!DOCTYPE html>
        <html><head><meta name="viewport" content="width=device-width, initial-scale=1.0">
        <style>
          $vars
          $figCss
          html, body { margin: 0; padding: 8px; background: $bgHex; color: $fgHex; font-family: -apple-system, sans-serif; overflow: hidden; }
          svg { width: 100% !important; height: auto !important; display: block; }
        </style></head>
        <body>
          <div id="wrap" class="fig">$svgMarkup</div>
          <script>
            (function() {
              const svg = document.querySelector('#wrap svg');
              if (svg) {
                svg.classList.add('fig');
                if (!svg.querySelector('#arrow')) {
                  const NS = 'http://www.w3.org/2000/svg';
                  const defs = document.createElementNS(NS, 'defs');
                  defs.innerHTML = '<marker id="arrow" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path class="arrowhead" d="M2 1L8 5L2 9" fill="none" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></marker>';
                  svg.insertBefore(defs, svg.firstChild);
                }
              }
              setTimeout(() => {
                const h = Math.ceil(document.body.scrollHeight);
                if (window.AndroidSize && h > 0) window.AndroidSize.onHeight(h);
              }, 60);
            })();
          </script>
        </body></html>
        """.trimIndent()
    }
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(if (palette.isDark) Color(0xFF1C1C20) else Color(0xFFFAFAFA))
            .border(1.dp, palette.codeBorder, RoundedCornerShape(14.dp))
    ) {
        AndroidView(
            factory = { ctx ->
                WebView(ctx).apply {
                    setBackgroundColor(AndroidColor.TRANSPARENT)
                    settings.javaScriptEnabled = true
                    settings.loadWithOverviewMode = true
                    settings.useWideViewPort = true
                    isVerticalScrollBarEnabled = false
                    isHorizontalScrollBarEnabled = false
                    addJavascriptInterface(object {
                        @JavascriptInterface
                        fun onHeight(h: Int) {
                            post { heightDp = h.coerceIn(80, 420) }
                        }
                    }, "AndroidSize")
                }
            },
            update = { webView ->
                webView.loadDataWithBaseURL(null, html, "text/html", "utf-8", null)
            },
            modifier = Modifier.fillMaxWidth().height(heightDp.dp)
        )
    }
}

@Composable
private fun PlotFigureCard(rawJson: String, palette: FairyPalette) {
    val bgHex = if (palette.isDark) "#1c1c20" else "#ffffff"
    val fgHex = if (palette.isDark) "#e8e8ec" else "#18181b"
    val gridHex = if (palette.isDark) "rgba(255,255,255,0.10)" else "rgba(0,0,0,0.08)"
    val axisHex = if (palette.isDark) "rgba(255,255,255,0.38)" else "rgba(0,0,0,0.35)"
    val safeJson = remember(rawJson) { rawJson.replace("</", "<\\/") }
    val html = remember(safeJson, palette.isDark) {
        """
        <!DOCTYPE html>
        <html><head><meta name="viewport" content="width=device-width, initial-scale=1.0">
        <style>
          html, body { margin: 0; padding: 0; background: $bgHex; color: $fgHex; font-family: sans-serif; overflow: hidden; }
          svg { width: 100%; height: 240px; display: block; }
        </style></head>
        <body><svg id="s" viewBox="0 0 420 250"></svg>
        <script>
        (function(){
          try {
            const spec = $safeJson;
            const svg = document.getElementById('s');
            const NS = 'http://www.w3.org/2000/svg';
            const el = (tag, attrs, text) => {
              const e = document.createElementNS(NS, tag);
              for (const k in attrs) e.setAttribute(k, attrs[k]);
              if (text != null) e.textContent = text;
              svg.appendChild(e);
              return e;
            };
            const prep = expr => String(expr)
              .replace(/\^/g, '**')
              .replace(/\bln\(/g, 'Math.log(')
              .replace(/\blog\(/g, 'Math.log10(')
              .replace(/\b(sin|cos|tan|asin|acos|atan|sqrt|abs|exp|floor|ceil|pow)\(/g, 'Math.$1(')
              .replace(/\bpi\b/gi, 'Math.PI')
              .replace(/\be\b/g, 'Math.E');
            const colors = ['#3045dc', '#e06c5e', '#2e9e65', '#e59f24', '#8b5cf6', '#06b6d4'];
            const pad = { l: 42, r: 16, t: 28, b: 30 };
            const W = 420 - pad.l - pad.r, H = 250 - pad.t - pad.b;
            const xr = Array.isArray(spec.x) && spec.x.length === 2 ? spec.x : [-10, 10];
            const curves = [];
            let ymin = Infinity, ymax = -Infinity;
            (spec.functions || []).slice(0, 6).forEach((fn, idx) => {
              const pts = [];
              if (Array.isArray(fn.param) && fn.param.length === 2) {
                const tr = Array.isArray(fn.t) && fn.t.length === 2 ? fn.t : [0, Math.PI * 2];
                const fx = new Function('t', 'return ' + prep(fn.param[0]));
                const fy = new Function('t', 'return ' + prep(fn.param[1]));
                for (let i = 0; i <= 240; i++) {
                  const t = tr[0] + (tr[1] - tr[0]) * i / 240;
                  const x = fx(t), y = fy(t);
                  if (Number.isFinite(x) && Number.isFinite(y)) {
                    pts.push([x, y]);
                    if (y < ymin) ymin = y;
                    if (y > ymax) ymax = y;
                  }
                }
              } else if (fn.expr) {
                const f = new Function('x', 'return ' + prep(fn.expr));
                for (let i = 0; i <= 240; i++) {
                  const x = xr[0] + (xr[1] - xr[0]) * i / 240;
                  const y = f(x);
                  if (Number.isFinite(y) && Math.abs(y) < 1e6) {
                    pts.push([x, y]);
                    if (y < ymin) ymin = y;
                    if (y > ymax) ymax = y;
                  } else {
                    pts.push(null);
                  }
                }
              }
              curves.push({ pts, color: colors[idx % colors.length], label: fn.label || fn.expr || '' });
            });
            const yr = Array.isArray(spec.y) && spec.y.length === 2 ? spec.y :
              (Number.isFinite(ymin) && Number.isFinite(ymax) && ymax > ymin
                ? [ymin - (ymax - ymin) * 0.1, ymax + (ymax - ymin) * 0.1]
                : [-1, 1]);
            const sx = x => pad.l + (x - xr[0]) / (xr[1] - xr[0]) * W;
            const sy = y => pad.t + H - (y - yr[0]) / (yr[1] - yr[0]) * H;

            if (spec.title) {
              el('text', { x: 210, y: 17, 'text-anchor': 'middle', fill: '$fgHex', 'font-size': 12.5, 'font-weight': 600 }, spec.title);
            }
            for (let i = 0; i <= 4; i++) {
              const gx = pad.l + W * i / 4, gy = pad.t + H * i / 4;
              el('line', { x1: gx, y1: pad.t, x2: gx, y2: pad.t + H, stroke: '$gridHex' });
              el('line', { x1: pad.l, y1: gy, x2: pad.l + W, y2: gy, stroke: '$gridHex' });
              const xv = (xr[0] + (xr[1] - xr[0]) * i / 4).toFixed(1).replace(/\.0$/, '');
              const yv = (yr[1] - (yr[1] - yr[0]) * i / 4).toFixed(1).replace(/\.0$/, '');
              el('text', { x: gx, y: pad.t + H + 15, 'text-anchor': 'middle', fill: '$axisHex', 'font-size': 9.5 }, xv);
              el('text', { x: pad.l - 6, y: gy + 3, 'text-anchor': 'end', fill: '$axisHex', 'font-size': 9.5 }, yv);
            }
            if (xr[0] <= 0 && xr[1] >= 0) el('line', { x1: sx(0), y1: pad.t, x2: sx(0), y2: pad.t + H, stroke: '$axisHex', 'stroke-width': 1.2 });
            if (yr[0] <= 0 && yr[1] >= 0) el('line', { x1: pad.l, y1: sy(0), x2: pad.l + W, y2: sy(0), stroke: '$axisHex', 'stroke-width': 1.2 });

            curves.forEach(c => {
              let d = '', pen = false;
              c.pts.forEach(p => {
                if (!p) { pen = false; return; }
                const px = sx(p[0]), py = sy(p[1]);
                if (py < pad.t - 40 || py > pad.t + H + 40) { pen = false; return; }
                d += (pen ? 'L' : 'M') + px.toFixed(1) + ',' + py.toFixed(1);
                pen = true;
              });
              if (d) el('path', { d, fill: 'none', stroke: c.color, 'stroke-width': 2 });
            });
            (spec.points || []).forEach(pt => {
              if (typeof pt.x === 'number' && typeof pt.y === 'number') {
                const px = sx(pt.x), py = sy(pt.y);
                el('circle', { cx: px, cy: py, r: 3.5, fill: '#e06c5e' });
                if (pt.label) el('text', { x: px + 6, y: py - 5, fill: '$fgHex', 'font-size': 10 }, pt.label);
              }
            });
          } catch (e) {
            document.body.innerText = 'Plot error: ' + e.message;
          }
        })();
        </script></body></html>
        """.trimIndent()
    }
    Box(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(14.dp))
            .background(if (palette.isDark) Color(0xFF1C1C20) else Color.White)
            .border(1.dp, palette.codeBorder, RoundedCornerShape(14.dp))
            .padding(4.dp)
    ) {
        AndroidView(
            factory = { ctx ->
                WebView(ctx).apply {
                    setBackgroundColor(AndroidColor.TRANSPARENT)
                    settings.javaScriptEnabled = true
                    isVerticalScrollBarEnabled = false
                    isHorizontalScrollBarEnabled = false
                }
            },
            update = { webView ->
                webView.loadDataWithBaseURL(null, html, "text/html", "utf-8", null)
            },
            modifier = Modifier.fillMaxWidth().height(250.dp)
        )
    }
}

@Composable
private fun CodeBlockCard(lang: String, code: String) {
    val palette = LocalFairyPalette.current
    val clipboard = LocalClipboardManager.current
    var copied by remember { mutableStateOf(false) }

    LaunchedEffect(copied) {
        if (copied) {
            delay(1600)
            copied = false
        }
    }

    Column(
        modifier = Modifier
            .fillMaxWidth()
            .clip(RoundedCornerShape(12.dp))
            .background(palette.codeBg)
            .border(1.dp, palette.codeBorder, RoundedCornerShape(12.dp))
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 12.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically
        ) {
            Text(
                text = lang.ifBlank { "code" },
                style = MaterialTheme.typography.labelSmall.copy(
                    fontFamily = FontFamily.Monospace,
                    color = palette.inkSecondary
                )
            )
            Row(
                modifier = Modifier
                    .clip(RoundedCornerShape(8.dp))
                    .clickable {
                        clipboard.setText(AnnotatedString(code))
                        copied = true
                    }
                    .padding(horizontal = 6.dp, vertical = 2.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                AnimatedContent(targetState = copied, label = "copyIcon") { isCopied ->
                    Icon(
                        imageVector = if (isCopied) Icons.Rounded.Check else Icons.Rounded.ContentCopy,
                        contentDescription = "Copy",
                        tint = if (isCopied) palette.success else palette.inkSecondary,
                        modifier = Modifier.size(13.dp)
                    )
                }
                Spacer(Modifier.width(4.dp))
                Text(
                    text = if (copied) "Copied" else "Copy",
                    style = MaterialTheme.typography.labelSmall.copy(
                        color = if (copied) palette.success else palette.inkSecondary
                    )
                )
            }
        }
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .background(palette.codeBorder.copy(alpha = 0.5f))
                .height(1.dp)
        )
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState())
                .padding(10.dp)
        ) {
            Text(
                text = code,
                style = MaterialTheme.typography.bodyMedium.copy(
                    fontFamily = FontFamily.Monospace,
                    fontSize = 12.5.sp,
                    lineHeight = 18.sp,
                    color = palette.ink
                )
            )
        }
    }
}

@Composable
fun highlightSearchText(text: String, query: String): AnnotatedString {
    val palette = LocalFairyPalette.current
    val q = query.trim()
    if (q.isEmpty()) return AnnotatedString(text)
    return buildAnnotatedString {
        append(text)
        var start = 0
        while (true) {
            val idx = text.indexOf(q, startIndex = start, ignoreCase = true)
            if (idx < 0) break
            addStyle(SpanStyle(background = palette.highlight), idx, idx + q.length)
            start = idx + q.length
        }
    }
}

private fun toSuperscript(s: String): String {
    val map = mapOf(
        '0' to '⁰', '1' to '¹', '2' to '²', '3' to '³', '4' to '⁴',
        '5' to '⁵', '6' to '⁶', '7' to '⁷', '8' to '⁸', '9' to '⁹',
        '+' to '⁺', '-' to '⁻', '=' to '⁼', '(' to '⁽', ')' to '⁾', 'n' to 'ⁿ', 'i' to 'ⁱ'
    )
    return s.map { map[it] ?: it }.joinToString("")
}

private fun toSubscript(s: String): String {
    val map = mapOf(
        '0' to '₀', '1' to '₁', '2' to '₂', '3' to '₃', '4' to '₄',
        '5' to '₅', '6' to '₆', '7' to '₇', '8' to '₈', '9' to '₉',
        '+' to '₊', '-' to '₋', '=' to '₌', '(' to '₍', ')' to '₎',
        'a' to 'ₐ', 'e' to 'ₑ', 'i' to 'ᵢ', 'k' to 'ₖ', 'm' to 'ₘ', 'n' to 'ₙ', 'o' to 'ₒ', 'p' to 'ₚ', 'x' to 'ₓ'
    )
    return s.map { map[it] ?: it }.joinToString("")
}

private fun prettifyMath(raw: String): String {
    var s = raw
        .replace(Regex("\\\\underline\\s*\\{([^}]+)\\}")) { "${it.groupValues[1]}\u0332" }
        .replace(Regex("\\\\underline\\s+([A-Za-z])")) { "${it.groupValues[1]}\u0332" }
        .replace(Regex("\\\\(mathrm|text|textbf|mathbf|mathit|boxed|operatorname)\\{([^}]*)\\}")) { it.groupValues[2] }
        .replace(Regex("\\^\\{([^}]+)\\}")) { toSuperscript(it.groupValues[1]) }
        .replace(Regex("\\^([0-9+\\-ni])")) { toSuperscript(it.groupValues[1]) }
        .replace(Regex("_\\{([^}]+)\\}")) { toSubscript(it.groupValues[1]) }
        .replace(Regex("_([0-9+\\-aeikmnopx])")) { toSubscript(it.groupValues[1]) }
        .replace("\\qquad", "   ").replace("\\quad", "  ").replace("\\,", " ").replace("\\;", " ")
        .replace("\\alpha", "α").replace("\\beta", "β").replace("\\gamma", "γ")
        .replace("\\delta", "δ").replace("\\epsilon", "ε").replace("\\theta", "θ")
        .replace("\\lambda", "λ").replace("\\mu", "μ").replace("\\pi", "π")
        .replace("\\sigma", "σ").replace("\\omega", "ω").replace("\\phi", "φ")
        .replace("\\Delta", "Δ").replace("\\Sigma", "Σ").replace("\\Omega", "Ω")
        .replace("\\infty", "∞").replace("\\sum", "∑").replace("\\prod", "∏")
        .replace("\\int", "∫").replace("\\partial", "∂").replace("\\nabla", "∇")
        .replace("\\times", "×").replace("\\cdot", "·").replace("\\pm", "±")
        .replace("\\le", "≤").replace("\\ge", "≥").replace("\\neq", "≠")
        .replace("\\approx", "≈").replace("\\sim", "~").replace("\\equiv", "≡")
        .replace("\\rightarrow", "→").replace("\\to", "→")
        .replace("\\leftarrow", "←").replace("\\Rightarrow", "⇒").replace("\\in", "∈")
        .replace("\\sqrt", "√")
    return s.trim()
}

private fun formatInline(text: String, highlightQuery: String, palette: FairyPalette): AnnotatedString {
    val base = buildAnnotatedString {
        var i = 0
        val n = text.length
        while (i < n) {
            // Inline code `...`
            if (text[i] == '`') {
                val end = text.indexOf('`', i + 1)
                if (end > i) {
                    withStyle(
                        SpanStyle(
                            fontFamily = FontFamily.Monospace,
                            fontSize = 13.sp,
                            background = palette.codeBg,
                            color = palette.ink
                        )
                    ) {
                        append(" ${text.substring(i + 1, end)} ")
                    }
                    i = end + 1
                    continue
                }
            }

            // Inline math $...$
            if (text[i] == '$' && (i == 0 || text[i - 1] != '\\') && i + 1 < n && text[i + 1] != '$') {
                val end = text.indexOf('$', i + 1)
                if (end > i + 1 && !text.substring(i + 1, end).contains('\n')) {
                    withStyle(
                        SpanStyle(
                            fontFamily = FontFamily.Serif,
                            fontStyle = FontStyle.Italic,
                            color = palette.ink
                        )
                    ) {
                        append(prettifyMath(text.substring(i + 1, end)))
                    }
                    i = end + 1
                    continue
                }
            }

            // Markdown link [label](url)
            if (text[i] == '[') {
                val closeBracket = text.indexOf(']', i + 1)
                if (closeBracket > i + 1 && closeBracket + 1 < n && text[closeBracket + 1] == '(') {
                    val closeParen = text.indexOf(')', closeBracket + 2)
                    if (closeParen > closeBracket + 2) {
                        val label = text.substring(i + 1, closeBracket)
                        withStyle(
                            SpanStyle(
                                color = palette.accent,
                                fontWeight = FontWeight.Medium,
                                textDecoration = TextDecoration.Underline
                            )
                        ) {
                            append(label)
                        }
                        i = closeParen + 1
                        continue
                    }
                }
            }

            // Bold + italic ***...***
            if (text.startsWith("***", i)) {
                val end = text.indexOf("***", i + 3)
                if (end > i + 3) {
                    withStyle(SpanStyle(fontWeight = FontWeight.SemiBold, fontStyle = FontStyle.Italic, color = palette.ink)) {
                        append(text.substring(i + 3, end))
                    }
                    i = end + 3
                    continue
                }
            }

            // Bold **...** or __...__
            if (text.startsWith("**", i) || text.startsWith("__", i)) {
                val delim = text.substring(i, i + 2)
                val end = text.indexOf(delim, i + 2)
                if (end > i + 2) {
                    withStyle(SpanStyle(fontWeight = FontWeight.SemiBold, color = palette.ink)) {
                        append(formatInline(text.substring(i + 2, end), "", palette))
                    }
                    i = end + 2
                    continue
                }
            }

            // Strikethrough ~~...~~
            if (text.startsWith("~~", i)) {
                val end = text.indexOf("~~", i + 2)
                if (end > i + 2) {
                    withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough, color = palette.inkSecondary)) {
                        append(text.substring(i + 2, end))
                    }
                    i = end + 2
                    continue
                }
            }

            // Italic *...*
            if (text[i] == '*' && i + 1 < n && !text[i + 1].isWhitespace()) {
                val end = text.indexOf('*', i + 1)
                if (end > i + 1 && !text.substring(i + 1, end).contains('\n')) {
                    withStyle(SpanStyle(fontStyle = FontStyle.Italic, color = palette.ink)) {
                        append(text.substring(i + 1, end))
                    }
                    i = end + 1
                    continue
                }
            }

            append(text[i])
            i++
        }
    }

    val q = highlightQuery.trim()
    if (q.isEmpty()) return base
    return buildAnnotatedString {
        append(base)
        val plain = base.text
        var start = 0
        while (true) {
            val idx = plain.indexOf(q, startIndex = start, ignoreCase = true)
            if (idx < 0) break
            addStyle(SpanStyle(background = palette.highlight), idx, idx + q.length)
            start = idx + q.length
        }
    }
}

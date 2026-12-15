package com.rikka.fairy.ui

import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.keyframes
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.unit.Dp

/**
 * Native Jetpack Compose port of Fairy's signature Big Blue Eye (`FairyEye.tsx`):
 * outer blue disc, rotating lids, breathing sclera, layered iris & pupil, specular highlight.
 */
@Composable
fun FairyEye(
    size: Dp,
    thinking: Boolean = false,
    still: Boolean = false,
    modifier: Modifier = Modifier
) {
    val transition = rememberInfiniteTransition(label = "fairyEye")

    val lidsAngle by transition.animateFloat(
        initialValue = 0f,
        targetValue = 360f,
        animationSpec = infiniteRepeatable(
            animation = tween(15000, easing = LinearEasing),
            repeatMode = RepeatMode.Restart
        ),
        label = "lids"
    )

    val scleraScale by transition.animateFloat(
        initialValue = 0.985f,
        targetValue = 1.015f,
        animationSpec = infiniteRepeatable(
            animation = tween(2200, easing = FastOutSlowInEasing),
            repeatMode = RepeatMode.Reverse
        ),
        label = "sclera"
    )

    val glanceX by transition.animateFloat(
        initialValue = 0f,
        targetValue = 0f,
        animationSpec = infiniteRepeatable(
            animation = keyframes {
                durationMillis = 2200
                0f at 0
                -8f at 500
                8f at 1150
                4f at 1650
                0f at 2200
            },
            repeatMode = RepeatMode.Restart
        ),
        label = "glanceX"
    )

    val glanceY by transition.animateFloat(
        initialValue = 0f,
        targetValue = 0f,
        animationSpec = infiniteRepeatable(
            animation = keyframes {
                durationMillis = 2200
                0f at 0
                -3f at 500
                -2f at 1150
                4.5f at 1650
                0f at 2200
            },
            repeatMode = RepeatMode.Restart
        ),
        label = "glanceY"
    )

    val blinkScaleY by transition.animateFloat(
        initialValue = 1f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = keyframes {
                durationMillis = 6200
                1f at 0
                1f at 2850
                0.12f at 2960
                1f at 3080
                1f at 6200
            },
            repeatMode = RepeatMode.Restart
        ),
        label = "blink"
    )

    Canvas(modifier = modifier.size(size)) {
        val s = this.size.minDimension / 160f
        val center = Offset(80f * s, 80f * s)

        // Outer soft blue halo
        drawCircle(
            brush = Brush.radialGradient(
                0.80f to Color.Transparent,
                0.87f to Color(0x475B7BFF),
                0.96f to Color(0x105B7BFF),
                1.00f to Color.Transparent,
                center = center,
                radius = 79f * s
            ),
            radius = 79f * s,
            center = center
        )

        // Outer blue disc
        drawCircle(
            brush = Brush.linearGradient(
                0.0f to Color(0xFF4053F0),
                0.54f to Color(0xFF3045DC),
                1.0f to Color(0xFF3D50C8),
                start = Offset(32f * s, 0f),
                end = Offset(128f * s, 160f * s)
            ),
            radius = 68f * s,
            center = center
        )
        drawCircle(
            color = Color(0xFFF2FBFF),
            radius = 68f * s,
            center = center,
            style = Stroke(width = 1.2f * s)
        )

        val discClip = Path().apply {
            addOval(
                androidx.compose.ui.geometry.Rect(
                    left = (80f - 67f) * s,
                    top = (80f - 67f) * s,
                    right = (80f + 67f) * s,
                    bottom = (80f + 67f) * s
                )
            )
        }

        // Rotating deep blue lids
        clipPath(discClip) {
            rotate(degrees = if (still) 3f else lidsAngle, pivot = center) {
                drawCircle(color = Color(0xFF2B3388), radius = 51.75f * s, center = center)
                drawRoundRect(
                    color = Color(0xFF2B3388),
                    topLeft = Offset(37f * s, 37f * s),
                    size = Size(86f * s, 86f * s),
                    cornerRadius = CornerRadius(2f * s, 2f * s)
                )
            }
        }

        // Breathing sclera
        val sc = if (still) 1f else scleraScale
        scale(scaleX = sc, scaleY = sc, pivot = center) {
            drawCircle(color = Color(0xFFEEF0F5), radius = 48f * s, center = center)
            drawCircle(
                brush = Brush.radialGradient(
                    0.82f to Color.Transparent,
                    0.875f to Color(0x47FFFFFF),
                    1.0f to Color.Transparent,
                    center = center,
                    radius = 56f * s
                ),
                radius = 56f * s,
                center = center
            )
        }

        // Iris + pupil + specular highlight
        val ix = if (!still && thinking) glanceX * s else 0f
        val iy = if (!still && thinking) glanceY * s else 0f
        val sy = if (!still && !thinking) blinkScaleY else 1f

        scale(scaleX = 1f, scaleY = sy, pivot = center) {
            translate(left = ix, top = iy) {
                drawCircle(color = Color(0xFF9DAEE0), radius = 33f * s, center = center)
                drawCircle(color = Color(0xFFEEF0F5), radius = 24.15f * s, center = center)
                drawCircle(color = Color(0xFF317BCF), radius = 23.5f * s, center = center)
                drawCircle(color = Color(0xFF3B3D8A), radius = 16f * s, center = center)

                val hlCenter = Offset(98f * s, 100.5f * s)
                drawCircle(
                    brush = Brush.radialGradient(
                        0.53f to Color.Transparent,
                        0.62f to Color(0x6EF5F8FD),
                        1.0f to Color.Transparent,
                        center = hlCenter,
                        radius = 18f * s
                    ),
                    radius = 18f * s,
                    center = hlCenter
                )
                drawCircle(color = Color(0xFFF5F8FD), radius = 11f * s, center = hlCenter)
            }
        }
    }
}

/**
 * Minimalist single-stroke Big Eye icon for the drawer ("Talk with Fairy"),
 * visually matching the 1.7px line weight of "+" and "Search".
 */
@Composable
fun FairyLineEyeIcon(
    color: Color,
    size: Dp,
    modifier: Modifier = Modifier
) {
    Canvas(modifier = modifier.size(size)) {
        val s = this.size.minDimension / 24f
        val c = Offset(12f * s, 12f * s)
        val stroke = Stroke(width = 1.75f * s)
        drawCircle(color = color, radius = 8.8f * s, center = c, style = stroke)
        drawCircle(color = color, radius = 4.6f * s, center = c, style = stroke)
        drawCircle(color = color, radius = 1.75f * s, center = c)
        drawCircle(color = color, radius = 0.85f * s, center = Offset(13.8f * s, 10.2f * s))
    }
}

/**
 * Native Jetpack Compose port of desktop's `thinking-blobs.svg`:
 * two sky-blue (#6ABCE2) clay blobs merging, stretching with a viscous gooey bridge,
 * splitting, and rotating slowly (6s rotation, 1.4s merge/split cycle).
 */
@Composable
fun ThinkingBlobsIndicator(
    size: Dp,
    color: Color = Color(0xFF6ABCE2),
    modifier: Modifier = Modifier
) {
    val transition = rememberInfiniteTransition(label = "thinkingBlobs")

    val rotation by transition.animateFloat(
        initialValue = 0f,
        targetValue = 360f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 6000, easing = LinearEasing),
            repeatMode = RepeatMode.Restart
        ),
        label = "blobsRot"
    )

    // Offset from center in SVG 280x280 space: 12 -> 15 -> 59 -> 61 -> 57 -> 12
    val offset by transition.animateFloat(
        initialValue = 12f,
        targetValue = 12f,
        animationSpec = infiniteRepeatable(
            animation = keyframes {
                durationMillis = 1400
                12f at 0
                15f at 196
                59f at 644
                61f at 784
                57f at 952
                12f at 1400
            },
            repeatMode = RepeatMode.Restart
        ),
        label = "blobsOffset"
    )

    val rx by transition.animateFloat(
        initialValue = 37f,
        targetValue = 37f,
        animationSpec = infiniteRepeatable(
            animation = keyframes {
                durationMillis = 1400
                37f at 0
                38f at 196
                40f at 560
                34f at 756
                36f at 980
                37f at 1400
            },
            repeatMode = RepeatMode.Restart
        ),
        label = "blobsRx"
    )

    val ry by transition.animateFloat(
        initialValue = 36f,
        targetValue = 36f,
        animationSpec = infiniteRepeatable(
            animation = keyframes {
                durationMillis = 1400
                36f at 0
                35f at 196
                32f at 560
                38f at 756
                36f at 980
                36f at 1400
            },
            repeatMode = RepeatMode.Restart
        ),
        label = "blobsRy"
    )

    Canvas(modifier = modifier.size(size)) {
        val s = this.size.minDimension / 280f
        val cx = 140f * s
        val cy = 140f * s
        val dx = offset * s
        val rX = rx * s
        val rY = ry * s

        rotate(degrees = rotation, pivot = Offset(cx, cy)) {
            val leftCenter = Offset(cx - dx, cy)
            val rightCenter = Offset(cx + dx, cy)

            // Viscous metaball bridge when blobs are close / stretching apart
            val t = ((56f - offset) / 44f).coerceIn(0f, 1f)
            if (t > 0.04f) {
                val pinchY = rY * (0.14f + 0.78f * t * t)
                val bridge = Path().apply {
                    moveTo(leftCenter.x, cy - rY * 0.92f)
                    cubicTo(
                        cx - dx * 0.35f, cy - pinchY,
                        cx + dx * 0.35f, cy - pinchY,
                        rightCenter.x, cy - rY * 0.92f
                    )
                    lineTo(rightCenter.x, cy + rY * 0.92f)
                    cubicTo(
                        cx + dx * 0.35f, cy + pinchY,
                        cx - dx * 0.35f, cy + pinchY,
                        leftCenter.x, cy + rY * 0.92f
                    )
                    close()
                }
                drawPath(path = bridge, color = color)
            }

            drawOval(
                color = color,
                topLeft = Offset(leftCenter.x - rX, leftCenter.y - rY),
                size = Size(rX * 2f, rY * 2f)
            )
            drawOval(
                color = color,
                topLeft = Offset(rightCenter.x - rX, rightCenter.y - rY),
                size = Size(rX * 2f, rY * 2f)
            )
        }
    }
}

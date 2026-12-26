package io.github.just05me.windowshare.ui

import android.content.Context
import android.provider.Settings
import android.view.HapticFeedbackConstants
import androidx.compose.animation.core.SpringSpec
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.composed
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathParser
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.PI
import kotlin.math.abs

// ---------- Движение (по WWDC «Designing Fluid Interfaces») ----------

/**
 * Пружина в терминах Apple: затухание (1 - без перелёта, меньше - с отскоком)
 * и отклик в секундах. Пружина всегда начинает с текущего значения и скорости,
 * поэтому любое движение можно перехватить на середине.
 */
fun <T> appleSpring(damping: Float = 1f, response: Float = 0.35f): SpringSpec<T> {
    val omega = 2 * PI / response
    return spring(dampingRatio = damping, stiffness = (omega * omega).toFloat())
}

/** Куда долетит брошенное: как прокрутка с замедлением (функция из примеров Apple). */
fun project(velocity: Float, deceleration: Float = 0.998f): Float =
    (velocity / 1000f) * deceleration / (1f - deceleration)

/** Мягкий упор за краем: чем дальше за край, тем меньше элемент слушается пальца. */
fun rubberband(overshoot: Float, dimension: Float, c: Float = 0.55f): Float =
    (overshoot * dimension * c) / (dimension + c * abs(overshoot))

fun clampRubber(value: Float, min: Float, max: Float, dimension: Float): Float = when {
    value < min -> min - rubberband(min - value, dimension)
    value > max -> max + rubberband(value - max, dimension)
    else -> value
}

/** Пользователь выключил анимации в настройках Android: пружины заменяются простыми переходами. */
fun reducedMotion(context: Context): Boolean =
    Settings.Global.getFloat(context.contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f

/** Отклик на нажатие сразу при касании: лёгкое сжатие и щелчок вибрацией. Действие - при отпускании. */
fun Modifier.pressable(enabled: Boolean = true, onClick: () -> Unit): Modifier = composed {
    val view = LocalView.current
    var pressed by remember { mutableStateOf(false) }
    val scale by animateFloatAsState(if (pressed) 0.96f else 1f, appleSpring(1f, 0.25f), label = "press")
    graphicsLayer {
        scaleX = scale
        scaleY = scale
    }.pointerInput(enabled, onClick) {
        if (!enabled) return@pointerInput
        detectTapGestures(
            onPress = {
                pressed = true
                view.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                tryAwaitRelease()
                pressed = false
            },
            onTap = { onClick() },
        )
    }
}

// ---------- Цвета и шрифты ----------

private val Dark = darkColorScheme(
    primary = Color(0xFF0A84FF), onPrimary = Color.White,
    background = Color.Black, onBackground = Color.White,
    surface = Color(0xFF1C1C1E), onSurface = Color.White,
    surfaceVariant = Color(0xFF2C2C2E), onSurfaceVariant = Color(0xFF8E8E93),
    error = Color(0xFFFF453A), outline = Color(0xFF38383A),
)

private val Light = lightColorScheme(
    primary = Color(0xFF007AFF), onPrimary = Color.White,
    background = Color(0xFFF2F2F7), onBackground = Color.Black,
    surface = Color.White, onSurface = Color.Black,
    surfaceVariant = Color(0xFFE5E5EA), onSurfaceVariant = Color(0xFF6C6C70),
    error = Color(0xFFFF3B30), outline = Color(0xFFD1D1D6),
)

/** Крупный текст - плотнее (отрицательный межбуквенный интервал), мелкий - чуть свободнее. */
private val AppType = Typography(
    headlineLarge = TextStyle(fontSize = 34.sp, lineHeight = 41.sp, fontWeight = FontWeight.Bold, letterSpacing = (-0.4).sp),
    titleLarge = TextStyle(fontSize = 22.sp, lineHeight = 28.sp, fontWeight = FontWeight.SemiBold, letterSpacing = (-0.2).sp),
    titleMedium = TextStyle(fontSize = 17.sp, lineHeight = 22.sp, fontWeight = FontWeight.SemiBold),
    bodyLarge = TextStyle(fontSize = 17.sp, lineHeight = 22.sp),
    bodyMedium = TextStyle(fontSize = 15.sp, lineHeight = 20.sp),
    bodySmall = TextStyle(fontSize = 13.sp, lineHeight = 18.sp, letterSpacing = 0.1.sp),
    labelLarge = TextStyle(fontSize = 17.sp, lineHeight = 22.sp, fontWeight = FontWeight.SemiBold),
)

@Composable
fun AppTheme(content: @Composable () -> Unit) {
    MaterialTheme(colorScheme = if (isSystemInDarkTheme()) Dark else Light, typography = AppType, content = content)
}

/** Полупрозрачный тёмный материал для элементов поверх картинки. */
val Glass = Color(0xD91C1C1E)
val GlassEdge = Color(0x2EFFFFFF)

// ---------- Значки (контуры Material Icons, Apache 2.0) ----------

object AppIcons {
    val Laptop = icon("M20 18c1.1 0 1.99-.9 1.99-2L22 6c0-1.1-.9-2-2-2H4c-1.1 0-2 .9-2 2v10c0 1.1.9 2 2 2H0v2h24v-2h-4zM4 6h16v10H4V6z")
    val More = icon("M6 10c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2zm12 0c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2zm-6 0c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2z")
    val Wifi = icon("M1 9l2 2c4.97-4.97 13.03-4.97 18 0l2-2C16.93 2.93 7.08 2.93 1 9zm8 8 3 3 3-3c-1.65-1.66-4.34-1.66-6 0zm-4-4 2 2c2.76-2.76 7.24-2.76 10 0l2-2C15.14 9.14 8.87 9.14 5 13z")
    val Keyboard = icon("M20 5H4c-1.1 0-1.99.9-1.99 2L2 17c0 1.1.9 2 2 2h16c1.1 0 2-.9 2-2V7c0-1.1-.9-2-2-2zm-9 3h2v2h-2V8zm0 3h2v2h-2v-2zM8 8h2v2H8V8zm0 3h2v2H8v-2zm-1 2H5v-2h2v2zm0-3H5V8h2v2zm9 7H8v-2h8v2zm0-4h-2v-2h2v2zm0-3h-2V8h2v2zm3 3h-2v-2h2v2zm0-3h-2V8h2v2z")
    val KeyboardHide = icon("M20 3H4c-1.1 0-1.99.9-1.99 2L2 15c0 1.1.9 2 2 2h16c1.1 0 2-.9 2-2V5c0-1.1-.9-2-2-2zm-9 3h2v2h-2V6zm0 3h2v2h-2V9zM8 6h2v2H8V6zm0 3h2v2H8V9zm-1 2H5V9h2v2zm0-3H5V6h2v2zm9 7H8v-2h8v2zm0-4h-2V9h2v2zm0-3h-2V6h2v2zm3 3h-2V9h2v2zm0-3h-2V6h2v2zm-7 15 4-4H8l4 4z")
    val Windows = icon("M3 5H1v16c0 1.1.9 2 2 2h16v-2H3V5zm18-4H7c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V3c0-1.1-.9-2-2-2zm0 16H7V3h14v14z")
    val Overview = icon("M3 13h8V3H3v10zm0 8h8v-6H3v6zm10 0h8V11h-8v10zm0-18v6h8V3h-8z")

    private fun icon(path: String) = ImageVector.Builder(
        defaultWidth = 24.dp, defaultHeight = 24.dp, viewportWidth = 24f, viewportHeight = 24f,
    ).addPath(PathParser().parsePathString(path).toNodes(), fill = SolidColor(Color.Black)).build()
}

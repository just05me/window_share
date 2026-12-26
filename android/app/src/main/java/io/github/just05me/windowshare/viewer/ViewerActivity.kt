package io.github.just05me.windowshare.viewer

import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.view.HapticFeedbackConstants
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.AnimationVector2D
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.VectorConverter
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableDoubleStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.input.pointer.PointerInputScope
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.input.pointer.util.VelocityTracker
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import io.github.just05me.windowshare.net.Advertiser
import io.github.just05me.windowshare.net.Laptops
import io.github.just05me.windowshare.net.Receiver
import io.github.just05me.windowshare.net.Wire
import io.github.just05me.windowshare.ui.AppIcons
import io.github.just05me.windowshare.ui.AppTheme
import io.github.just05me.windowshare.ui.Glass
import io.github.just05me.windowshare.ui.GlassEdge
import io.github.just05me.windowshare.ui.appleSpring
import io.github.just05me.windowshare.ui.clampRubber
import io.github.just05me.windowshare.ui.pressable
import io.github.just05me.windowshare.ui.project
import io.github.just05me.windowshare.ui.reducedMotion
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlin.math.abs
import kotlin.math.roundToInt

enum class Phase { Waiting, Connecting, Streaming }
enum class PairStep { Asking, WaitingLaptop, Done, Failed }

data class PairUi(
    val laptop: String,
    val code: String,
    val step: PairStep = PairStep.Asking,
    val laptopAccepted: Boolean = false,
    val error: String? = null,
)
enum class Mode { Touch, Trackpad }

class ViewerModel {
    var phase by mutableStateOf(Phase.Waiting)
    var videoW by mutableIntStateOf(1920)
    var videoH by mutableIntStateOf(1080)
    var fps by mutableDoubleStateOf(0.0)
    var decodeMs by mutableDoubleStateOf(0.0)
    var mode by mutableStateOf(Mode.Touch)
    var menuOpen by mutableStateOf(false)
    var ended by mutableStateOf<String?>(null)
    var deviceName = ""
    var reducedMotion = false

    // Курсор в режиме тачпада, доля ширины и высоты экрана ноутбука.
    var cursorX = 0.5f
    var cursorY = 0.5f

    /** Клавиатура телефона открыта. */
    var keyboardOpen by mutableStateOf(false)

    /** Ctrl, Alt, Super, выбранные на панели: действуют на следующую клавишу. */
    var armed by mutableStateOf(emptySet<Int>())

    /** Привязанные ноутбуки (имена) и текущий. */
    var laptops by mutableStateOf(emptyList<String>())
    var laptopName by mutableStateOf("")

    /** Идёт привязка нового ноутбука: окно с кодом. */
    var pair by mutableStateOf<PairUi?>(null)

    /** Подсказка к жесту («Обзор», «Переключение окон»), гаснет сама. */
    var hud by mutableStateOf<String?>(null)
    var hudSerial by mutableIntStateOf(0)

    fun showHud(text: String) {
        hud = text
        hudSerial++
    }
}

/** Клавиши и сочетания ноутбука. Модификаторы с панели держатся до следующей клавиши. */
class RemoteKeys(private val receiver: Receiver, private val model: ViewerModel) : KeySink {
    var input: RemoteInputView? = null

    override fun text(codePoint: Int) = receiver.text(codePoint)

    override fun key(keysym: Int) {
        val modifiers = model.armed
        receiver.tap(keysym, modifiers)
        if (modifiers.isNotEmpty()) model.armed = emptySet()
    }

    override fun hasModifiers() = model.armed.isNotEmpty()

    override fun combo(keysym: Int, modifiers: List<Int>) = receiver.tap(keysym, (modifiers + model.armed).distinct())

    /** Клавиша с панели: курсор на ноутбуке сдвинулся, клавиатура забывает сочиняемое слово. */
    fun press(keysym: Int) {
        key(keysym)
        input?.forget()
    }

    fun toggle(modifier: Int) {
        model.armed = if (modifier in model.armed) model.armed - modifier else model.armed + modifier
    }

    /** Предыдущее окно: Alt+Tab. */
    fun previousWindow() = receiver.tap(Keysym.TAB, listOf(Keysym.ALT))

    /** Обзор окон GNOME: Super. */
    fun overview() = receiver.tap(Keysym.SUPER)

    /** Соседний рабочий стол: Super+Page Down или Super+Page Up. */
    fun workspace(next: Boolean) = receiver.tap(if (next) Keysym.PAGE_DOWN else Keysym.PAGE_UP, listOf(Keysym.SUPER))
}

/**
 * Экран показа: картинка ноутбука во весь экран телефона и управление пальцем.
 * Пока экран открыт, телефон объявляет себя в сети, и приложение на ноутбуке видит его.
 */
class ViewerActivity : ComponentActivity(), Receiver.Listener {
    private lateinit var receiver: Receiver
    private lateinit var advertiser: Advertiser
    private val model = ViewerModel()
    private lateinit var keys: RemoteKeys
    private var wifiLock: WifiManager.WifiLock? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        WindowCompat.setDecorFitsSystemWindows(window, false)
        WindowInsetsControllerCompat(window, window.decorView).apply {
            hide(WindowInsetsCompat.Type.systemBars())
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        }
        advertiser = Advertiser(this)
        model.deviceName = advertiser.deviceName()
        model.reducedMotion = reducedMotion(this)
        model.laptops = Laptops.load(this).map { it.name }
        receiver = Receiver(this, model.deviceName, this)
        keys = RemoteKeys(receiver, model)
        advertiser.start()
        receiver.start()
        // Без этого Wi-Fi телефона засыпает между пакетами: точка доступа копит кадры
        // и отдаёт их пачками с опозданием, часть теряется.
        val wifi = applicationContext.getSystemService(WIFI_SERVICE) as WifiManager
        @Suppress("DEPRECATION")
        val lockMode = if (Build.VERSION.SDK_INT >= 29) WifiManager.WIFI_MODE_FULL_LOW_LATENCY else WifiManager.WIFI_MODE_FULL_HIGH_PERF
        wifiLock = wifi.createWifiLock(lockMode, "windowshare:viewer").apply {
            setReferenceCounted(false)
            acquire()
        }
        setContent {
            AppTheme {
                ViewerScreen(model, receiver, keys, onClose = ::finish)
                PairingSheet(model) { accept ->
                    receiver.confirmPairing(accept)
                    model.pair = model.pair?.let { if (accept) it.copy(step = PairStep.WaitingLaptop) else null }
                }
            }
        }
        // Невидимое поле ввода - обычный View рядом с Compose, а не внутри него:
        // так фокус и клавиатура телефона достаются именно ему.
        val input = RemoteInputView(this, keys)
        addContentView(input, ViewGroup.LayoutParams(1, 1))
        keys.input = input
    }

    override fun onDestroy() {
        wifiLock?.release()
        advertiser.stop()
        receiver.stop()
        super.onDestroy()
    }

    override fun onSession(width: Int, height: Int, laptop: String) = runOnUiThread {
        model.videoW = width
        model.videoH = height
        model.laptopName = laptop
        model.ended = null
        model.phase = Phase.Connecting
    }

    override fun onFirstFrame() = runOnUiThread {
        model.phase = Phase.Streaming
        if (Build.VERSION.SDK_INT >= 30) window.decorView.performHapticFeedback(HapticFeedbackConstants.CONFIRM)
    }

    override fun onStats(fps: Double, decodeMs: Double) = runOnUiThread {
        model.fps = fps
        model.decodeMs = decodeMs
    }

    override fun onEnded(reason: String) = runOnUiThread {
        model.phase = Phase.Waiting
        model.ended = reason
    }

    override fun onPairCode(laptop: String, code: String) = runOnUiThread {
        model.pair = PairUi(laptop, code)
        window.decorView.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
    }

    override fun onPairLaptopAccepted() = runOnUiThread {
        model.pair = model.pair?.copy(laptopAccepted = true)
    }

    override fun onPaired(laptop: String) = runOnUiThread {
        model.laptops = Laptops.load(this).map { it.name }
        model.pair = (model.pair ?: PairUi(laptop, "")).copy(step = PairStep.Done)
        if (Build.VERSION.SDK_INT >= 30) window.decorView.performHapticFeedback(HapticFeedbackConstants.CONFIRM)
    }

    override fun onPairFailed(reason: String) = runOnUiThread {
        model.pair = (model.pair ?: PairUi("", "")).copy(step = PairStep.Failed, error = reason)
        if (Build.VERSION.SDK_INT >= 30) window.decorView.performHapticFeedback(HapticFeedbackConstants.REJECT)
    }
}

@Composable
private fun ViewerScreen(model: ViewerModel, receiver: Receiver, keys: RemoteKeys, onClose: () -> Unit) {
    val view = LocalView.current
    val density = LocalDensity.current
    val imeBottom = WindowInsets.ime.getBottom(density).toFloat()
    val keyboardShown = imeBottom > 0f
    LaunchedEffect(keyboardShown) {
        model.keyboardOpen = keyboardShown
        if (!keyboardShown) model.armed = emptySet()
    }
    val toggleKeyboard: () -> Unit = { if (model.keyboardOpen) keys.input?.hide() else keys.input?.show() }
    BackHandler {
        when {
            model.menuOpen -> model.menuOpen = false
            model.keyboardOpen -> keys.input?.hide()
            else -> onClose()
        }
    }
    BoxWithConstraints(Modifier.fillMaxSize().background(Color.Black)) {
        val screenW = constraints.maxWidth.toFloat()
        val screenH = constraints.maxHeight.toFloat()
        val barH = with(density) { 52.dp.toPx() }
        // С клавиатурой картинка ужимается в место над клавиатурой и панелью: виден весь экран ноутбука.
        val availH = if (keyboardShown) (screenH - imeBottom - barH).coerceAtLeast(screenH * 0.25f) else screenH
        val aspect = model.videoW.toFloat() / model.videoH
        val videoW = if (screenW / availH > aspect) availH * aspect else screenW
        val videoH = videoW / aspect
        Box(
            Modifier
                .align(if (keyboardShown) Alignment.TopCenter else Alignment.Center)
                .size(with(density) { videoW.toDp() }, with(density) { videoH.toDp() }),
        ) {
            AndroidView(
                factory = { ctx ->
                    SurfaceView(ctx).apply {
                        holder.addCallback(object : SurfaceHolder.Callback {
                            override fun surfaceCreated(h: SurfaceHolder) = receiver.setSurface(h.surface)
                            override fun surfaceChanged(h: SurfaceHolder, f: Int, w: Int, hh: Int) {}
                            override fun surfaceDestroyed(h: SurfaceHolder) = receiver.setSurface(null)
                        })
                    }
                },
                modifier = Modifier.fillMaxSize(),
            )
            Box(Modifier.fillMaxSize().pointerInput(model.mode) { remoteGestures(model, receiver, keys, view, toggleKeyboard) })
        }

        val buttonSize = with(density) { 56.dp.toPx() }
        val margin = with(density) { 16.dp.toPx() }
        val button = remember { Animatable(Offset(screenW - buttonSize - margin, (screenH - buttonSize) / 2), Offset.VectorConverter) }
        StatusChip(model, Modifier.align(Alignment.TopCenter).padding(top = 16.dp))
        GestureHud(model, Modifier.align(Alignment.TopCenter).padding(top = 16.dp))
        if (keyboardShown) {
            KeyBar(model, keys, onHide = { keys.input?.hide() }, Modifier.align(Alignment.BottomCenter).padding(bottom = with(density) { imeBottom.toDp() }))
        } else {
            FloatingControl(model, button, screenW, screenH, buttonSize, margin)
        }
        ControlMenu(model, keys, button.value, buttonSize, screenW, screenH, onKeyboard = toggleKeyboard, onClose = onClose)
    }
}

// ---------- Жесты на картинке ----------

/**
 * «Касание»: палец - это указатель. Касание - щелчок, удержание - правый щелчок,
 * ведение - перетаскивание с зажатой кнопкой.
 * «Тачпад»: палец ведёт указатель от текущего места. Касание - щелчок,
 * касание двумя пальцами - правый щелчок, удержание и ведение - перетаскивание.
 * В обоих режимах: два пальца - прокрутка; три пальца вбок - переключение окон
 * (Alt держится, пока пальцы на экране, каждый шаг - Tab), три пальца вверх или вниз - обзор,
 * касание тремя пальцами - клавиатура; четыре пальца вбок - рабочие столы.
 */
private suspend fun PointerInputScope.remoteGestures(
    model: ViewerModel,
    r: Receiver,
    keys: RemoteKeys,
    view: View,
    onToggleKeyboard: () -> Unit,
) {
    val slop = viewConfiguration.touchSlop
    val longPressMs = 450L
    val stepPx = 32.dp.toPx()
    val windowStepPx = 72.dp.toPx()
    val swipePx = 56.dp.toPx()
    awaitEachGesture {
        val down = awaitFirstDown(requireUnconsumed = false)
        val mode = model.mode
        val w = size.width.toFloat().coerceAtLeast(1f)
        val h = size.height.toFloat().coerceAtLeast(1f)
        val start = down.position
        val t0 = down.uptimeMillis
        var last = start
        var lastCount = 1
        var maxPointers = 1
        var moved = false
        var holding = false
        var longPressed = false
        var scrollX = 0f
        var scrollY = 0f
        // Три и четыре пальца: сдвиг с тех пор, как пальцев стало столько, и направление.
        var multiX = 0f
        var multiY = 0f
        var axis = 0 // 0 - не выбрано, 1 - вбок, 2 - вверх или вниз
        var altHeld = false
        var windowSteps = 0
        // Отклик сразу при касании: в режиме «касание» указатель встаёт под палец.
        if (mode == Mode.Touch) r.move(start.x / w, start.y / h)
        var lastTime = t0
        while (true) {
            // Удержание отсчитывается от касания, мелкие движения пальца в пределах допуска его не сбрасывают.
            val event = if (!moved && !longPressed && maxPointers == 1) {
                withTimeoutOrNull((longPressMs - (lastTime - t0)).coerceAtLeast(1L)) { awaitPointerEvent() }
            } else {
                awaitPointerEvent()
            }
            if (event == null) {
                // Палец держат на месте: удержание.
                longPressed = true
                view.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                if (mode == Mode.Touch) {
                    r.click(Wire.BUTTON_RIGHT)
                } else {
                    r.button(Wire.BUTTON_LEFT, true)
                    holding = true
                }
                continue
            }
            lastTime = event.changes.firstOrNull()?.uptimeMillis ?: lastTime
            val pressed = event.changes.filter { it.pressed }
            if (pressed.isEmpty()) break
            maxPointers = maxOf(maxPointers, pressed.size)
            val centroid = pressed.fold(Offset.Zero) { acc, c -> acc + c.position } / pressed.size.toFloat()
            // Палец добавили или убрали: центр прыгает, такой шаг не считаем.
            val delta = if (pressed.size == lastCount) centroid - last else Offset.Zero
            lastCount = pressed.size
            last = centroid
            if (maxPointers >= 3) {
                moved = true
                if (holding) {
                    r.button(Wire.BUTTON_LEFT, false)
                    holding = false
                }
                multiX += delta.x
                multiY += delta.y
                if (axis == 0 && (abs(multiX) > slop * 2 || abs(multiY) > slop * 2)) {
                    axis = if (abs(multiX) >= abs(multiY)) 1 else 2
                }
                if (axis == 1 && maxPointers == 3) {
                    if (!altHeld) {
                        r.key(Keysym.ALT, true)
                        altHeld = true
                    }
                    val steps = 1 + ((abs(multiX) - slop * 2) / windowStepPx).toInt().coerceAtLeast(0)
                    val target = if (multiX >= 0) steps else -steps
                    while (windowSteps != target) {
                        if (target > windowSteps) {
                            r.tap(Keysym.TAB)
                            windowSteps++
                        } else {
                            r.tap(Keysym.TAB, listOf(Keysym.SHIFT))
                            windowSteps--
                        }
                        view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                    }
                    model.showHud("Переключение окон")
                }
            } else if (pressed.size >= 2) {
                moved = true
                if (holding) {
                    r.button(Wire.BUTTON_LEFT, false)
                    holding = false
                }
                // Естественная прокрутка: палец вверх - содержимое вверх (колесо вниз).
                scrollY -= delta.y
                scrollX -= delta.x
                val sy = (scrollY / stepPx).toInt()
                val sx = (scrollX / stepPx).toInt()
                if (sy != 0 || sx != 0) {
                    r.scroll(sx, sy)
                    scrollY -= sy * stepPx
                    scrollX -= sx * stepPx
                }
            } else if (maxPointers == 1) {
                if (!moved && (centroid - start).getDistance() > slop) {
                    moved = true
                    if (mode == Mode.Touch && !longPressed) {
                        r.button(Wire.BUTTON_LEFT, true)
                        holding = true
                    }
                }
                if (mode == Mode.Touch) {
                    if (moved) r.move(centroid.x / w, centroid.y / h)
                } else if (moved || holding) {
                    val k = 1.6f
                    model.cursorX = (model.cursorX + delta.x / w * k).coerceIn(0f, 1f)
                    model.cursorY = (model.cursorY + delta.y / h * k).coerceIn(0f, 1f)
                    r.move(model.cursorX, model.cursorY)
                }
            }
            event.changes.forEach { it.consume() }
        }
        when {
            // Пальцы подняли: окно, выбранное в переключателе GNOME, становится активным.
            altHeld -> r.key(Keysym.ALT, false)
            maxPointers >= 3 && axis == 2 && abs(multiY) > swipePx -> {
                keys.overview()
                model.showHud("Обзор")
                view.performHapticFeedback(HapticFeedbackConstants.CONTEXT_CLICK)
            }
            maxPointers >= 4 && axis == 1 && abs(multiX) > swipePx -> {
                // Как на тачпаде: пальцы влево - стол справа.
                keys.workspace(next = multiX < 0)
                model.showHud(if (multiX < 0) "Рабочий стол справа" else "Рабочий стол слева")
                view.performHapticFeedback(HapticFeedbackConstants.CONTEXT_CLICK)
            }
            maxPointers == 3 && axis == 0 && lastTime - t0 < 350 -> {
                view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                onToggleKeyboard()
            }
            holding -> r.button(Wire.BUTTON_LEFT, false)
            !moved && !longPressed -> {
                r.click(if (maxPointers >= 2) Wire.BUTTON_RIGHT else Wire.BUTTON_LEFT)
                view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
            }
        }
    }
}

// ---------- Плашки ----------

@Composable
private fun StatusChip(model: ViewerModel, modifier: Modifier) {
    val waiting = if (model.laptops.isEmpty()) {
        "Не привязан. На ноутбуке в Window Share нажмите «Привязать» рядом с «${model.deviceName}»"
    } else {
        "Жду ноутбук «${model.laptops.first()}»: он подключится сам"
    }
    val text = when {
        model.pair != null -> null
        model.phase == Phase.Waiting -> model.ended?.let { "$it. $waiting" } ?: waiting
        model.phase == Phase.Connecting -> "Подключаюсь к «${model.laptopName}»"
        else -> null
    }
    var shown by remember { mutableStateOf(text ?: "") }
    if (text != null) shown = text
    val progress = remember { Animatable(0f) }
    LaunchedEffect(text != null) {
        val target = if (text != null) 1f else 0f
        if (model.reducedMotion) progress.animateTo(target, tween(150)) else progress.animateTo(target, appleSpring(1f, 0.35f))
    }
    if (progress.value <= 0.01f) return
    Row(
        modifier
            .graphicsLayer {
                alpha = progress.value
                // Приходит сверху и уходит туда же.
                translationY = (1f - progress.value) * -24.dp.toPx()
            }
            .clip(RoundedCornerShape(20.dp))
            .background(Glass)
            .border(1.dp, GlassEdge, RoundedCornerShape(20.dp))
            .padding(horizontal = 16.dp, vertical = 10.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        if (model.phase != Phase.Streaming) PulseDot(model.reducedMotion)
        Text(shown, color = Color.White, style = MaterialTheme.typography.bodyMedium)
    }
}

/** Подсказка к жесту: появляется сверху, гаснет через секунду после последнего шага. */
@Composable
private fun GestureHud(model: ViewerModel, modifier: Modifier) {
    val text = model.hud
    var shown by remember { mutableStateOf("") }
    if (text != null) shown = text
    val progress = remember { Animatable(0f) }
    LaunchedEffect(text != null) {
        val target = if (text != null) 1f else 0f
        if (model.reducedMotion) progress.animateTo(target, tween(120)) else progress.animateTo(target, appleSpring(1f, 0.3f))
    }
    LaunchedEffect(model.hudSerial) {
        if (model.hud != null) {
            delay(900)
            model.hud = null
        }
    }
    if (progress.value <= 0.01f) return
    Text(
        shown,
        color = Color.White,
        style = MaterialTheme.typography.bodyMedium,
        modifier = modifier
            .graphicsLayer {
                alpha = progress.value
                translationY = (1f - progress.value) * -16.dp.toPx()
            }
            .clip(RoundedCornerShape(18.dp))
            .background(Glass)
            .border(1.dp, GlassEdge, RoundedCornerShape(18.dp))
            .padding(horizontal = 16.dp, vertical = 8.dp),
    )
}

@Composable
private fun PulseDot(reduced: Boolean) {
    val alpha = if (reduced) {
        1f
    } else {
        val t = rememberInfiniteTransition(label = "pulse")
        t.animateFloat(0.35f, 1f, infiniteRepeatable(tween(700, easing = LinearEasing), RepeatMode.Reverse), label = "dot").value
    }
    Box(Modifier.size(8.dp).graphicsLayer { this.alpha = alpha }.clip(CircleShape).background(MaterialTheme.colorScheme.primary))
}

// ---------- Плавающая кнопка ----------

/**
 * Тянется точно за пальцем (с той точки, где её взяли). После броска летит по инерции
 * к ближайшему краю: место приземления считается по скорости пальца, пружина начинает
 * с той же скорости, без шва. За краем экрана - мягкий упор. Касание открывает меню.
 */
@Composable
private fun FloatingControl(
    model: ViewerModel,
    offset: Animatable<Offset, AnimationVector2D>,
    screenW: Float,
    screenH: Float,
    size: Float,
    margin: Float,
) {
    val view = LocalView.current
    val scope = rememberCoroutineScope()
    var pressed by remember { mutableStateOf(false) }
    val scale = remember { Animatable(1f) }
    LaunchedEffect(pressed) { scale.animateTo(if (pressed) 0.9f else 1f, appleSpring(1f, 0.2f)) }
    val maxX = screenW - size - margin
    val maxY = screenH - size - margin
    val anchors = listOf(
        Offset(margin, margin), Offset(margin, (screenH - size) / 2), Offset(margin, maxY),
        Offset(maxX, margin), Offset(maxX, (screenH - size) / 2), Offset(maxX, maxY),
    )
    Box(
        Modifier
            .offset { IntOffset(offset.value.x.roundToInt(), offset.value.y.roundToInt()) }
            .size(56.dp)
            .graphicsLayer {
                scaleX = scale.value
                scaleY = scale.value
            }
            .shadow(14.dp, CircleShape)
            .clip(CircleShape)
            .background(Glass)
            .border(1.dp, GlassEdge, CircleShape)
            .pointerInput(screenW, screenH) {
                val tracker = VelocityTracker()
                awaitEachGesture {
                    val down = awaitFirstDown()
                    pressed = true
                    // Перехват на лету: движение продолжается с того места, где кнопка сейчас на экране.
                    scope.launch { offset.stop() }
                    tracker.resetTracking()
                    var raw = offset.value
                    tracker.addPosition(down.uptimeMillis, raw + down.position)
                    var dragged = false
                    var travelled = 0f
                    while (true) {
                        val change = awaitPointerEvent().changes.firstOrNull { it.id == down.id } ?: break
                        if (!change.pressed) break
                        val d = change.positionChange()
                        travelled += d.getDistance()
                        if (!dragged && travelled > viewConfiguration.touchSlop) dragged = true
                        if (dragged) {
                            raw += d
                            val target = Offset(
                                clampRubber(raw.x, margin, maxX, screenW),
                                clampRubber(raw.y, margin, maxY, screenH),
                            )
                            scope.launch { offset.snapTo(target) }
                            change.consume()
                        }
                        tracker.addPosition(change.uptimeMillis, raw + change.position)
                    }
                    pressed = false
                    if (!dragged) {
                        view.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
                        model.menuOpen = !model.menuOpen
                        return@awaitEachGesture
                    }
                    val v = tracker.calculateVelocity()
                    val projected = offset.value + Offset(project(v.x), project(v.y))
                    val target = anchors.minBy { (it - projected).getDistanceSquared() }
                    scope.launch {
                        if (model.reducedMotion) {
                            offset.animateTo(target, tween(200))
                        } else {
                            // Бросок нёс инерцию, поэтому лёгкий отскок уместен.
                            offset.animateTo(target, appleSpring(0.8f, 0.35f), initialVelocity = Offset(v.x, v.y))
                        }
                    }
                }
            },
        contentAlignment = Alignment.Center,
    ) {
        Icon(AppIcons.More, contentDescription = "Меню", tint = Color.White)
    }
}

// ---------- Меню ----------

/** Меню раскрывается из плавающей кнопки и сворачивается в неё же. */
@Composable
private fun ControlMenu(
    model: ViewerModel,
    keys: RemoteKeys,
    button: Offset,
    buttonSize: Float,
    screenW: Float,
    screenH: Float,
    onKeyboard: () -> Unit,
    onClose: () -> Unit,
) {
    val view = LocalView.current
    val density = LocalDensity.current
    val progress = remember { Animatable(0f) }
    LaunchedEffect(model.menuOpen) {
        val target = if (model.menuOpen) 1f else 0f
        if (model.reducedMotion) progress.animateTo(target, tween(150)) else progress.animateTo(target, appleSpring(1f, 0.3f))
    }
    if (progress.value <= 0.001f) return
    val menuW = with(density) { 300.dp.toPx() }
    val menuH = with(density) { 340.dp.toPx() }
    val gap = with(density) { 12.dp.toPx() }
    val onRight = button.x > screenW / 2
    val x = if (onRight) button.x - menuW - gap else button.x + buttonSize + gap
    val y = (button.y - with(density) { 24.dp.toPx() }).coerceIn(gap, (screenH - menuH).coerceAtLeast(gap))
    val originY = ((button.y + buttonSize / 2 - y) / menuH).coerceIn(0f, 1f)
    // Касание мимо меню закрывает его и не уходит на ноутбук.
    Box(Modifier.fillMaxSize().pointerInput(Unit) { detectTapGestures { model.menuOpen = false } })
    Column(
        Modifier
            .offset { IntOffset(x.roundToInt(), y.roundToInt()) }
            .width(300.dp)
            .graphicsLayer {
                alpha = progress.value
                val s = 0.85f + 0.15f * progress.value
                scaleX = s
                scaleY = s
                transformOrigin = TransformOrigin(if (onRight) 1f else 0f, originY)
            }
            .shadow(24.dp, RoundedCornerShape(22.dp))
            .clip(RoundedCornerShape(22.dp))
            .background(Glass)
            .border(1.dp, GlassEdge, RoundedCornerShape(22.dp))
            .pointerInput(Unit) { detectTapGestures { } }
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Управление", color = Color.White, style = MaterialTheme.typography.titleMedium)
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            MenuTile(AppIcons.Keyboard, "Клавиатура") {
                model.menuOpen = false
                onKeyboard()
            }
            MenuTile(AppIcons.Windows, "Окна") {
                model.menuOpen = false
                keys.previousWindow()
            }
            MenuTile(AppIcons.Overview, "Обзор") {
                model.menuOpen = false
                keys.overview()
            }
        }
        Segmented(listOf("Касание", "Тачпад"), if (model.mode == Mode.Touch) 0 else 1, model.reducedMotion) {
            model.mode = if (it == 0) Mode.Touch else Mode.Trackpad
            view.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
        }
        Text(
            (if (model.mode == Mode.Touch) {
                "Касание - щелчок, удержание - правый щелчок, ведение - перетаскивание."
            } else {
                "Палец ведёт указатель, касание - щелчок, касание двумя пальцами - правый щелчок."
            }) + " Два пальца - прокрутка. Три пальца: вбок - окна, вверх - обзор, касание - клавиатура.",
            color = Color(0xFFAEAEB2),
            style = MaterialTheme.typography.bodySmall,
        )
        if (model.phase == Phase.Streaming) {
            Text(
                String.format("%.0f кадр/с · декодирование %.0f мс", model.fps, model.decodeMs),
                color = Color(0xFF8E8E93),
                style = MaterialTheme.typography.bodySmall,
            )
        }
        Box(
            Modifier
                .fillMaxWidth()
                .height(44.dp)
                .clip(RoundedCornerShape(12.dp))
                .background(Color(0x26FF453A))
                .pointerInput(Unit) {
                    detectTapGestures(onPress = { view.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY) }) { onClose() }
                },
            contentAlignment = Alignment.Center,
        ) {
            Text("Отключить", color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.labelLarge)
        }
    }
}

/** Плитка действия, как в пункте управления. */
@Composable
private fun RowScope.MenuTile(icon: ImageVector, label: String, onClick: () -> Unit) {
    Column(
        Modifier
            .weight(1f)
            .pressable(onClick = onClick)
            .clip(RoundedCornerShape(14.dp))
            .background(Color(0x33FFFFFF))
            .padding(vertical = 10.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Icon(icon, contentDescription = null, tint = Color.White, modifier = Modifier.size(22.dp))
        Text(label, color = Color.White, style = MaterialTheme.typography.bodySmall)
    }
}

@Composable
private fun Segmented(options: List<String>, selected: Int, reduced: Boolean, onSelect: (Int) -> Unit) {
    BoxWithConstraints(
        Modifier.fillMaxWidth().height(36.dp).clip(RoundedCornerShape(10.dp)).background(Color(0x33FFFFFF)),
    ) {
        val w = maxWidth / options.size
        val x by animateDpAsState(w * selected, if (reduced) tween(120) else appleSpring(1f, 0.3f), label = "segment")
        Box(Modifier.offset(x = x).width(w).fillMaxHeight().padding(2.dp).clip(RoundedCornerShape(8.dp)).background(Color(0xFF636366)))
        Row(Modifier.fillMaxSize()) {
            options.forEachIndexed { i, label ->
                Box(
                    Modifier.weight(1f).fillMaxHeight().pointerInput(i) { detectTapGestures { onSelect(i) } },
                    contentAlignment = Alignment.Center,
                ) {
                    Text(label, color = Color.White, style = MaterialTheme.typography.bodyMedium)
                }
            }
        }
    }
}

// ---------- Панель клавиш над клавиатурой ----------

/** Клавиш, которых нет на клавиатуре телефона: Esc, Tab, модификаторы, стрелки. */
@Composable
private fun KeyBar(model: ViewerModel, keys: RemoteKeys, onHide: () -> Unit, modifier: Modifier) {
    Row(
        modifier
            .fillMaxWidth()
            .height(52.dp)
            .background(Glass)
            .padding(horizontal = 10.dp),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        KeyCap("Esc") { keys.press(Keysym.ESCAPE) }
        KeyCap("Tab") { keys.press(Keysym.TAB) }
        KeyCap("Ctrl", selected = Keysym.CONTROL in model.armed) { keys.toggle(Keysym.CONTROL) }
        KeyCap("Alt", selected = Keysym.ALT in model.armed) { keys.toggle(Keysym.ALT) }
        KeyCap("Super", selected = Keysym.SUPER in model.armed) { keys.toggle(Keysym.SUPER) }
        Spacer(Modifier.weight(1f))
        KeyCap("←") { keys.press(Keysym.LEFT) }
        KeyCap("↑") { keys.press(Keysym.UP) }
        KeyCap("↓") { keys.press(Keysym.DOWN) }
        KeyCap("→") { keys.press(Keysym.RIGHT) }
        KeyCap(icon = AppIcons.KeyboardHide) { onHide() }
    }
}

/** Клавиша панели: срабатывает сразу при касании, как настоящая. */
@Composable
private fun KeyCap(label: String = "", icon: ImageVector? = null, selected: Boolean = false, onPress: () -> Unit) {
    val view = LocalView.current
    val action by rememberUpdatedState(onPress)
    var pressed by remember { mutableStateOf(false) }
    val scale by animateFloatAsState(if (pressed) 0.92f else 1f, appleSpring(1f, 0.2f), label = "key")
    Box(
        Modifier
            .height(40.dp)
            .widthIn(min = 46.dp)
            .graphicsLayer {
                scaleX = scale
                scaleY = scale
            }
            .clip(RoundedCornerShape(9.dp))
            .background(
                when {
                    selected -> MaterialTheme.colorScheme.primary
                    pressed -> Color(0x55FFFFFF)
                    else -> Color(0x33FFFFFF)
                },
            )
            .pointerInput(Unit) {
                detectTapGestures(onPress = {
                    pressed = true
                    view.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
                    action()
                    tryAwaitRelease()
                    pressed = false
                })
            }
            .padding(horizontal = 12.dp),
        contentAlignment = Alignment.Center,
    ) {
        if (icon != null) {
            Icon(icon, contentDescription = "Скрыть клавиатуру", tint = Color.White, modifier = Modifier.size(22.dp))
        } else {
            Text(label, color = Color.White, style = MaterialTheme.typography.bodyMedium)
        }
    }
}

// ---------- Привязка ноутбука ----------

/**
 * Окно привязки: ноутбук, шестизначный код и «Привязать». Код должен совпасть с кодом
 * на ноутбуке: так никто в сети не подменит ключи. Появляется из середины с пружиной,
 * фон затемняется; после привязки гаснет само.
 */
@Composable
private fun PairingSheet(model: ViewerModel, onDecision: (Boolean) -> Unit) {
    val pair = model.pair
    var shown by remember { mutableStateOf(pair) }
    if (pair != null) shown = pair
    val progress = remember { Animatable(0f) }
    LaunchedEffect(pair != null) {
        val target = if (pair != null) 1f else 0f
        if (model.reducedMotion) progress.animateTo(target, tween(150)) else progress.animateTo(target, appleSpring(1f, 0.32f))
    }
    LaunchedEffect(pair?.step) {
        if (pair?.step == PairStep.Done) {
            delay(1400)
            model.pair = null
        }
    }
    val p = shown ?: return
    if (progress.value <= 0.01f) return
    Box(
        Modifier
            .fillMaxSize()
            .graphicsLayer { alpha = progress.value }
            .background(Color(0x99000000))
            .pointerInput(Unit) { detectTapGestures { } },
        contentAlignment = Alignment.Center,
    ) {
        Column(
            Modifier
                .width(340.dp)
                .graphicsLayer {
                    val s = 0.9f + 0.1f * progress.value
                    scaleX = s
                    scaleY = s
                }
                .shadow(24.dp, RoundedCornerShape(26.dp))
                .clip(RoundedCornerShape(26.dp))
                .background(Glass)
                .border(1.dp, GlassEdge, RoundedCornerShape(26.dp))
                .padding(24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                Modifier.size(56.dp).clip(CircleShape).background(MaterialTheme.colorScheme.primary.copy(alpha = 0.18f)),
                contentAlignment = Alignment.Center,
            ) {
                Icon(AppIcons.Laptop, contentDescription = null, tint = MaterialTheme.colorScheme.primary)
            }
            Text(
                when (p.step) {
                    PairStep.Done -> "Привязано"
                    PairStep.Failed -> "Не привязано"
                    else -> "Привязать ноутбук"
                },
                color = Color.White,
                style = MaterialTheme.typography.titleMedium,
            )
            if (p.laptop.isNotEmpty()) {
                Text("«${p.laptop}»", color = Color(0xFFAEAEB2), style = MaterialTheme.typography.bodyMedium)
            }
            if (p.step != PairStep.Failed && p.code.isNotEmpty()) {
                Text(
                    p.code,
                    color = Color.White,
                    style = MaterialTheme.typography.headlineLarge.copy(letterSpacing = 4.sp),
                )
            }
            Text(
                when (p.step) {
                    PairStep.Asking -> "Код такой же, как на ноутбуке?"
                    PairStep.WaitingLaptop -> "Жду подтверждения на ноутбуке"
                    PairStep.Done -> "Теперь ноутбук подключается к этому телефону сам"
                    PairStep.Failed -> p.error ?: "Привязка не удалась"
                },
                color = if (p.step == PairStep.Failed) MaterialTheme.colorScheme.error else Color(0xFFAEAEB2),
                style = MaterialTheme.typography.bodySmall,
            )
            if (p.laptopAccepted && p.step != PairStep.Done && p.step != PairStep.Failed) {
                Text("На ноутбуке подтвердили", color = Color(0xFF30D158), style = MaterialTheme.typography.bodySmall)
            }
            Spacer(Modifier.height(4.dp))
            when (p.step) {
                PairStep.Asking -> Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    SheetButton("Отмена", primary = false, modifier = Modifier.weight(1f)) { onDecision(false) }
                    SheetButton("Привязать", primary = true, modifier = Modifier.weight(1f)) { onDecision(true) }
                }
                PairStep.Failed -> SheetButton("Закрыть", primary = false, modifier = Modifier.fillMaxWidth()) { model.pair = null }
                else -> {}
            }
        }
    }
}

@Composable
private fun SheetButton(label: String, primary: Boolean, modifier: Modifier, onClick: () -> Unit) {
    Box(
        modifier
            .height(48.dp)
            .pressable(onClick = onClick)
            .clip(RoundedCornerShape(14.dp))
            .background(if (primary) MaterialTheme.colorScheme.primary else Color(0x33FFFFFF)),
        contentAlignment = Alignment.Center,
    ) {
        Text(label, color = Color.White, style = MaterialTheme.typography.labelLarge)
    }
}

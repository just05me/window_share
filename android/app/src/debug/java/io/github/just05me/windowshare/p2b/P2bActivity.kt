package io.github.just05me.windowshare.p2b

import android.app.Activity
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Rect
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.Gravity
import android.view.MotionEvent
import android.view.PixelCopy
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowInsets
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.TextView
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.SocketAddress
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ConcurrentHashMap
import kotlin.concurrent.thread

private const val TAG = "WS-P2B"

// Протокол window_share v1, см. desktop/src/proto.rs.
private const val MAGIC = 0x57
private const val VERSION = 1
private const val HEADER = 8
private const val VIDEO_HEADER = HEADER + 18
private const val PAYLOAD = 1200 - VIDEO_HEADER
private const val T_HELLO = 0x01
private const val T_HELLO_ACK = 0x02
private const val T_VIDEO = 0x10
private const val T_PARITY = 0x11
private const val T_FEEDBACK = 0x20
private const val T_KEYFRAME = 0x21
private const val T_PROBE = 0x30
private const val T_PONG = 0x31
private const val T_INPUT = 0x40
private const val T_INPUT_ACK = 0x41
private const val T_BYE = 0x50
private const val F_KEYFRAME = 0x01
private const val IN_MOVE = 1
private const val IN_BUTTON_DOWN = 2
private const val IN_BUTTON_UP = 3

/**
 * П2б: приём видео по своему протоколу поверх UDP, аппаратный декодер, касания как мышь.
 * Есть только в отладочной сборке. Сеанс начинает ноутбук (`window-share p2b-serve АДРЕС`),
 * телефон ждёт на UDP-порту 8791:
 *   adb shell am start -n io.github.just05me.windowshare/.p2b.P2bActivity --es token КЛЮЧ
 *
 * Замер: раз в секунду телефон шлёт probe, окно на ноутбуке меняет цвет середины экрана,
 * телефон копирует середину своего экрана (PixelCopy) и ловит смену цвета.
 * Это время от касания до картинки на экране телефона, без задержки самого дисплея.
 */
class P2bActivity : Activity(), SurfaceHolder.Callback {
    private lateinit var surfaceView: SurfaceView
    private lateinit var overlay: TextView
    private val main = Handler(Looper.getMainLooper())
    private val copyThread = HandlerThread("ws-pixelcopy").apply { start() }
    private val copyHandler by lazy { Handler(copyThread.looper) }
    @Volatile private var running = true
    @Volatile private var socket: DatagramSocket? = null
    @Volatile private var laptop: SocketAddress? = null
    @Volatile private var session = 0
    @Volatile private var surfaceReady = false
    @Volatile private var decoder: MediaCodec? = null
    private var token = ""
    private var videoW = 1920
    private var videoH = 1080
    private var codecId = 1

    // Приём (только поток приёма).
    private val frames = HashMap<Int, Frame>()
    private var lastDelivered = -1
    private var waitingKeyframe = true
    private var lastKeyRequest = 0L

    // Статистика.
    @Volatile private var framesRx = 0
    @Volatile private var packetsRx = 0
    @Volatile private var recovered = 0
    @Volatile private var dropped = 0
    @Volatile private var rendered = 0
    private val queuedAt = ConcurrentHashMap<Long, Long>()
    private val decodeMs = java.util.Collections.synchronizedList(mutableListOf<Double>())
    @Volatile private var decoderInfo = ""

    // Замер.
    @Volatile private var probeSentAt = 0L
    @Volatile private var probeExpectWhite = false
    private val probeResults = java.util.Collections.synchronizedList(mutableListOf<Double>())
    private val pongMs = java.util.Collections.synchronizedList(mutableListOf<Double>())
    private val pixel = Bitmap.createBitmap(8, 8, Bitmap.Config.ARGB_8888)

    // Надёжный ввод: номер → (пакет, время последней отправки).
    private val pendingInput = ConcurrentHashMap<Int, Pair<ByteArray, Long>>()
    @Volatile private var inputSeq = 1
    @Volatile private var lastMoveSent = 0L

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        token = intent.getStringExtra("token") ?: ""
        val port = intent.getIntExtra("port", 8791)
        surfaceView = SurfaceView(this)
        surfaceView.holder.addCallback(this)
        overlay = TextView(this).apply {
            setTextColor(Color.YELLOW)
            setBackgroundColor(0x99000000.toInt())
            textSize = 11f
            setPadding(16, 8, 16, 8)
        }
        val root = FrameLayout(this)
        root.setBackgroundColor(Color.BLACK)
        root.addView(surfaceView, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.CENTER))
        root.addView(overlay, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.TOP or Gravity.START))
        setContentView(root)
        window.insetsController?.hide(WindowInsets.Type.systemBars())
        surfaceView.setOnTouchListener { _, e -> onTouch(e); true }
        fitSurface()
        show("Адрес телефона: ${wifiAddress()}\nВпишите его в приложении на ноутбуке и нажмите «Показать экран».")
        thread(name = "ws-receive") { receiveLoop(port) }
        thread(name = "ws-output") { outputLoop() }
        thread(name = "ws-timer") { timerLoop() }
    }

    override fun onDestroy() {
        running = false
        send(header(T_BYE))
        socket?.close()
        runCatching { decoder?.stop(); decoder?.release() }
        copyThread.quitSafely()
        super.onDestroy()
    }

    override fun surfaceCreated(holder: SurfaceHolder) { surfaceReady = true }
    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}
    override fun surfaceDestroyed(holder: SurfaceHolder) { surfaceReady = false }

    /** Поверхность видео - по пропорциям экрана ноутбука, по центру, весь кадр виден. */
    private fun fitSurface() = main.post {
        val dm = resources.displayMetrics
        val sw = maxOf(dm.widthPixels, dm.heightPixels)
        val sh = minOf(dm.widthPixels, dm.heightPixels)
        val scale = minOf(sw.toFloat() / videoW, sh.toFloat() / videoH)
        surfaceView.layoutParams = FrameLayout.LayoutParams((videoW * scale).toInt(), (videoH * scale).toInt(), Gravity.CENTER)
    }

    private fun header(kind: Int, flags: Int = 0): ByteBuffer =
        ByteBuffer.allocate(1200).order(ByteOrder.LITTLE_ENDIAN).apply {
            put(MAGIC.toByte()); put(VERSION.toByte()); put(kind.toByte()); put(flags.toByte()); putInt(session)
        }

    private fun send(buf: ByteBuffer) {
        val to = laptop ?: return
        val s = socket ?: return
        runCatching { s.send(DatagramPacket(buf.array(), buf.position(), to)) }
    }

    private fun sendBytes(bytes: ByteArray) {
        val to = laptop ?: return
        runCatching { socket?.send(DatagramPacket(bytes, bytes.size, to)) }
    }

    // ---------- Приём и сборка кадров ----------

    private class Frame(val dataCount: Int, parityCount: Int, val length: Int, val keyframe: Boolean) {
        val data = arrayOfNulls<ByteArray>(dataCount)
        val parity = arrayOfNulls<ByteArray>(parityCount)
        var done = false
        fun size(i: Int) = if (i == dataCount - 1) length - i * PAYLOAD else PAYLOAD

        /** Собирает кадр, восстанавливая по одной потере на столбец. Возвращает (кадр, восстановлено). */
        fun tryComplete(): Pair<ByteArray, Int>? {
            var rec = 0
            val p = parity.size
            for (j in 0 until p) {
                val column = (j until dataCount step p)
                val missing = column.filter { data[it] == null }
                val par = parity[j]
                if (missing.size == 1 && par != null) {
                    val out = par.copyOf()
                    for (i in column) if (i != missing[0]) data[i]!!.forEachIndexed { k, b -> out[k] = (out[k].toInt() xor b.toInt()).toByte() }
                    data[missing[0]] = out.copyOf(size(missing[0]))
                    rec++
                }
            }
            if (data.any { it == null }) return null
            val all = ByteArray(length)
            var off = 0
            for (d in data) { System.arraycopy(d!!, 0, all, off, d.size); off += d.size }
            return all to rec
        }
    }

    private fun receiveLoop(port: Int) {
        val s = DatagramSocket(port).apply { receiveBufferSize = 4 shl 20 }
        socket = s
        val buf = ByteArray(2048)
        val packet = DatagramPacket(buf, buf.size)
        while (running) {
            try { s.receive(packet) } catch (e: Exception) { break }
            val bb = ByteBuffer.wrap(buf, 0, packet.length).order(ByteOrder.LITTLE_ENDIAN)
            if (packet.length < HEADER || bb.get(0).toInt() != MAGIC || bb.get(1).toInt() != VERSION) continue
            val kind = bb.get(2).toInt()
            val flags = bb.get(3).toInt()
            val sess = bb.getInt(4)
            if (kind == T_HELLO) {
                val tok = String(buf, HEADER, 6)
                if (token.isNotEmpty() && tok != token) { Log.w(TAG, "неверный ключ"); continue }
                if (sess != session) onHello(sess, packet.socketAddress, bb)
                val ack = header(T_HELLO_ACK); ack.put(buf, HEADER, 6); send(ack)
                continue
            }
            if (sess != session || session == 0) continue
            when (kind) {
                T_VIDEO, T_PARITY -> onVideo(kind, flags, bb, packet.length)
                T_PONG -> { val t = probeSentAt; if (t != 0L) pongMs.add((SystemClock.elapsedRealtimeNanos() - t) / 1e6) }
                T_INPUT_ACK -> pendingInput.remove(bb.getInt(HEADER))
                T_BYE -> { show("ноутбук закончил сеанс"); session = 0 }
            }
        }
    }

    private fun onHello(sess: Int, from: SocketAddress, bb: ByteBuffer) {
        session = sess
        laptop = from
        videoW = bb.getShort(HEADER + 6).toInt() and 0xffff
        videoH = bb.getShort(HEADER + 8).toInt() and 0xffff
        codecId = bb.get(HEADER + 10).toInt()
        frames.clear()
        lastDelivered = -1
        waitingKeyframe = true
        fitSurface()
        Log.i(TAG, "сеанс ${Integer.toHexString(sess)}: ${videoW}x$videoH, кодек ${if (codecId == 2) "H.265" else "H.264"}")
        startDecoder()
    }

    private fun startDecoder() {
        while (!surfaceReady && running) Thread.sleep(10)
        runCatching { decoder?.stop(); decoder?.release() }
        val mime = if (codecId == 2) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val format = MediaFormat.createVideoFormat(mime, videoW, videoH)
        if (Build.VERSION.SDK_INT >= 30) format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        format.setInteger(MediaFormat.KEY_PRIORITY, 0)
        val codec = MediaCodec.createDecoderByType(mime)
        val lowLatency = Build.VERSION.SDK_INT >= 30 && codec.codecInfo.getCapabilitiesForType(mime)
            .isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
        codec.configure(format, surfaceView.holder.surface, null, 0)
        codec.start()
        decoder = codec
        decoderInfo = "${codec.name}, режим низкой задержки: ${if (lowLatency) "есть" else "нет"}"
        Log.i(TAG, "декодер $decoderInfo")
    }

    private fun onVideo(kind: Int, flags: Int, bb: ByteBuffer, length: Int) {
        packetsRx++
        val frameId = bb.getInt(HEADER)
        val index = bb.getShort(HEADER + 4).toInt() and 0xffff
        val dataCount = bb.getShort(HEADER + 6).toInt() and 0xffff
        val parityCount = bb.getShort(HEADER + 8).toInt() and 0xffff
        val frameLen = bb.getInt(HEADER + 10)
        if (frameId <= lastDelivered) return
        val f = frames.getOrPut(frameId) { Frame(dataCount, parityCount, frameLen, flags and F_KEYFRAME != 0) }
        if (f.done) return
        val payload = bb.array().copyOfRange(VIDEO_HEADER, length)
        if (kind == T_VIDEO) f.data[index] = payload else f.parity[index - dataCount] = payload
        val (au, rec) = f.tryComplete() ?: return
        f.done = true
        recovered += rec
        framesRx++
        deliver(frameId, f.keyframe, au)
        frames.keys.removeAll { it <= frameId - 60 }
    }

    /** Кадры идут в декодер сразу. Пропуск номера = потеря: ждём ключевой кадр и просим его. */
    private fun deliver(frameId: Int, keyframe: Boolean, au: ByteArray) {
        if (frameId != lastDelivered + 1 && lastDelivered >= 0) {
            dropped += frameId - lastDelivered - 1
            waitingKeyframe = true
        }
        if (waitingKeyframe && !keyframe) {
            val now = SystemClock.elapsedRealtime()
            if (now - lastKeyRequest > 200) { send(header(T_KEYFRAME)); lastKeyRequest = now }
            lastDelivered = frameId
            return
        }
        waitingKeyframe = false
        lastDelivered = frameId
        val codec = decoder ?: return
        val index = runCatching { codec.dequeueInputBuffer(10_000) }.getOrDefault(-1)
        if (index < 0) { dropped++; waitingKeyframe = true; return }
        codec.getInputBuffer(index)?.apply { clear(); put(au) }
        val pts = frameId.toLong() * 1000
        queuedAt[pts] = SystemClock.elapsedRealtimeNanos()
        codec.queueInputBuffer(index, 0, au.size, pts, if (keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0)
    }

    // ---------- Вывод на экран ----------

    private fun outputLoop() {
        val info = MediaCodec.BufferInfo()
        while (running) {
            val codec = decoder
            if (codec == null) { Thread.sleep(5); continue }
            val index = runCatching { codec.dequeueOutputBuffer(info, 10_000) }.getOrDefault(-1)
            if (index < 0) continue
            queuedAt.remove(info.presentationTimeUs)?.let { decodeMs.add((SystemClock.elapsedRealtimeNanos() - it) / 1e6) }
            runCatching { codec.releaseOutputBuffer(index, true) }
            rendered++
            if (probeSentAt != 0L) checkProbe()
        }
    }

    /** Копирует середину экрана и проверяет, сменился ли цвет. */
    private fun checkProbe() {
        if (surfaceView.width == 0) return
        val cx = surfaceView.width / 2
        val cy = surfaceView.height / 2
        PixelCopy.request(surfaceView, Rect(cx - 4, cy - 4, cx + 4, cy + 4), pixel, { result ->
            val sent = probeSentAt
            if (result != PixelCopy.SUCCESS || sent == 0L) return@request
            val c = pixel.getPixel(4, 4)
            val luma = (Color.red(c) * 299 + Color.green(c) * 587 + Color.blue(c) * 114) / 1000
            if (if (probeExpectWhite) luma > 160 else luma < 96) {
                probeResults.add((SystemClock.elapsedRealtimeNanos() - sent) / 1e6)
                probeSentAt = 0L
            }
        }, copyHandler)
    }

    private fun currentLuma(): Int {
        if (surfaceView.width == 0) return -1
        val cx = surfaceView.width / 2
        val cy = surfaceView.height / 2
        val lock = Object()
        var luma = -1
        synchronized(lock) {
            PixelCopy.request(surfaceView, Rect(cx - 4, cy - 4, cx + 4, cy + 4), pixel, { result ->
                if (result == PixelCopy.SUCCESS) {
                    val c = pixel.getPixel(4, 4)
                    luma = (Color.red(c) * 299 + Color.green(c) * 587 + Color.blue(c) * 114) / 1000
                }
                synchronized(lock) { lock.notify() }
            }, copyHandler)
            lock.wait(500)
        }
        return luma
    }

    // ---------- Таймер: статистика, замеры, повтор надёжного ввода ----------

    private fun timerLoop() {
        var lastFeedback = 0L
        var lastProbe = 0L
        var lastShow = 0L
        var probeId = 0
        var renderedAtShow = 0
        while (running) {
            Thread.sleep(5)
            val now = SystemClock.elapsedRealtime()
            if (session == 0) continue
            if (now - lastFeedback >= 100) {
                lastFeedback = now
                val d = synchronized(decodeMs) { decodeMs.takeLast(30).let { if (it.isEmpty()) 0.0 else it.sorted()[it.size / 2] } }
                val fb = header(T_FEEDBACK)
                fb.putInt(framesRx); fb.putInt(packetsRx); fb.putInt(0); fb.putInt(recovered); fb.putInt(dropped)
                fb.putInt((d * 10).toInt()); fb.putInt(0)
                send(fb)
            }
            // Повтор нажатий без подтверждения раз в 50 мс.
            for ((seq, entry) in pendingInput) {
                if (now - entry.second >= 50) { sendBytes(entry.first); pendingInput[seq] = entry.first to now }
            }
            if (rendered > 30 && probeSentAt == 0L && now - lastProbe > 1000 && probeId < intent.getIntExtra("probes", 30)) {
                val luma = currentLuma()
                if (luma >= 0) {
                    probeExpectWhite = luma < 128
                    probeId++
                    val p = header(T_PROBE)
                    p.putInt(probeId)
                    probeSentAt = SystemClock.elapsedRealtimeNanos()
                    send(p)
                    lastProbe = now
                }
            } else if (probeSentAt != 0L && (SystemClock.elapsedRealtimeNanos() - probeSentAt) > 2_000_000_000L) {
                probeSentAt = 0L
            }
            if (now - lastShow >= 1000) {
                val fps = (rendered - renderedAtShow) * 1000.0 / (now - lastShow)
                renderedAtShow = rendered
                lastShow = now
                val r = synchronized(probeResults) { probeResults.sorted() }
                val probe = if (r.isEmpty()) "замер: ждём" else String.format(
                    "отклик (касание → экран телефона): n=%d, медиана %.0f мс, мин %.0f, макс %.0f",
                    r.size, r[r.size / 2], r.first(), r.last(),
                )
                val d = synchronized(decodeMs) { decodeMs.takeLast(60).sorted().let { if (it.isEmpty()) 0.0 else it[it.size / 2] } }
                val text = String.format(
                    "%s\n%.0f кадр/с на экране, декодирование %.1f мс, пакетов %d, восстановлено %d, потеряно кадров %d\n%s",
                    decoderInfo, fps, d, packetsRx, recovered, dropped, probe,
                )
                show(text)
                if (probeId > 0 && probeSentAt == 0L) Log.i(TAG, text.replace("\n", " | "))
            }
        }
    }

    // ---------- Касания → мышь ноутбука ----------

    private fun input(kind: Int, x: Float, y: Float, code: Int, reliable: Boolean) {
        val b = header(T_INPUT)
        val seq = inputSeq++
        b.put(kind.toByte()); b.putInt(seq); b.putFloat(x); b.putFloat(y); b.putInt(code)
        val bytes = b.array().copyOf(b.position())
        sendBytes(bytes)
        if (reliable) pendingInput[seq] = bytes to SystemClock.elapsedRealtime()
    }

    /** Режим «касание»: палец ставит указатель в точку, нажимает и ведёт с зажатой кнопкой. */
    private fun onTouch(e: MotionEvent) {
        if (session == 0 || surfaceView.width == 0) return
        val x = (e.x / surfaceView.width).coerceIn(0f, 1f)
        val y = (e.y / surfaceView.height).coerceIn(0f, 1f)
        when (e.actionMasked) {
            MotionEvent.ACTION_DOWN -> { input(IN_MOVE, x, y, 0, false); input(IN_BUTTON_DOWN, x, y, 1, true) }
            MotionEvent.ACTION_MOVE -> {
                val now = SystemClock.elapsedRealtime()
                if (now - lastMoveSent >= 8) { input(IN_MOVE, x, y, 0, false); lastMoveSent = now }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> { input(IN_MOVE, x, y, 0, false); input(IN_BUTTON_UP, x, y, 1, true) }
        }
    }

    private fun show(text: String) = main.post { overlay.text = text }

    /** IPv4-адрес телефона в домашней сети. */
    private fun wifiAddress(): String = runCatching {
        java.net.NetworkInterface.getNetworkInterfaces().toList()
            .filter { it.isUp && !it.isLoopback }
            .flatMap { it.inetAddresses.toList() }
            .filterIsInstance<java.net.Inet4Address>()
            .firstOrNull { it.isSiteLocalAddress }?.hostAddress
    }.getOrNull() ?: "не найден (подключите телефон к Wi-Fi)"
}

package io.github.just05me.windowshare.net

import android.media.MediaCodec
import android.media.MediaFormat
import android.os.Build
import android.os.SystemClock
import android.util.Log
import android.view.Surface
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.SocketAddress
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

/**
 * Приём экрана ноутбука по протоколу window_share и отправка ввода.
 *
 * Сеанс начинает ноутбук: присылает HELLO на UDP-порт 8791. Кадры собираются из пакетов
 * и сразу уходят в аппаратный декодер, который рисует прямо на поверхность экрана:
 * буфера против неравномерности сети нет, задержка не копится. Если кадр не собрался,
 * телефон просит ключевой кадр и до него показывает последний целый.
 */
class Receiver(private val listener: Listener) {
    interface Listener {
        fun onSession(width: Int, height: Int)
        fun onFirstFrame()
        fun onStats(fps: Double, decodeMs: Double)
        fun onEnded(reason: String)
    }

    @Volatile private var running = false
    @Volatile private var socket: DatagramSocket? = null
    @Volatile private var laptop: SocketAddress? = null
    @Volatile private var session = 0
    @Volatile private var lastPacketAt = 0L
    @Volatile private var decoder: MediaCodec? = null
    @Volatile private var surface: Surface? = null
    @Volatile private var needDecoder = false
    @Volatile private var firstFrameShown = false
    private var videoW = 1920
    private var videoH = 1080
    private var codecId = 1

    // Только поток приёма.
    private val frames = HashMap<Int, Frame>()
    private var lastDelivered = -1
    private var waitingKeyframe = true
    private var lastKeyRequest = 0L

    // Статистика для ноутбука.
    @Volatile private var framesRx = 0
    @Volatile private var packetsRx = 0
    @Volatile private var recovered = 0
    @Volatile private var dropped = 0
    @Volatile private var rendered = 0
    // Для разбора потерь.
    @Volatile private var decodersMade = 0
    @Volatile private var inputBusy = 0
    @Volatile private var keyRequests = 0
    @Volatile private var skippedWaitingKey = 0
    @Volatile private var inputsSent = 0
    @Volatile private var latePackets = 0
    private val queuedAt = ConcurrentHashMap<Long, Long>()
    private val decodeMs = java.util.Collections.synchronizedList(mutableListOf<Double>())

    // Пакеты из потока интерфейса: Android запрещает сеть в главном потоке, поэтому их шлёт отдельный поток.
    private val outbox = LinkedBlockingQueue<ByteArray>()

    // Надёжный ввод: номер → (пакет, время последней отправки). Номера свои в каждом сеансе,
    // ноутбук выполняет их строго по порядку. У движений номер 0: их не подтверждают.
    private val pendingInput = ConcurrentHashMap<Int, Pair<ByteArray, Long>>()
    private var inputSeq = 1

    // Где сейчас указатель (0..1): уходит вместе с кнопкой, чтобы щелчок попал куда надо,
    // даже если движение потерялось. NaN - неизвестно.
    @Volatile private var pointerX = Float.NaN
    @Volatile private var pointerY = Float.NaN

    fun start() {
        if (running) return
        running = true
        thread(name = "ws-receive") { receiveLoop() }
        thread(name = "ws-output") { outputLoop() }
        thread(name = "ws-timer") { timerLoop() }
        thread(name = "ws-send") { sendLoop() }
    }

    /** Закрыть экран показа: ноутбук сразу узнаёт об этом и не ждёт 5 секунд тишины. */
    fun stop() {
        running = false
        releaseDecoder()
        thread(name = "ws-stop") {
            sendHeader(Wire.T_BYE)
            socket?.close()
        }
    }

    /** Поверхность для картинки появилась или пропала (экран свернули). */
    fun setSurface(s: Surface?) {
        surface = s
        if (s == null) releaseDecoder() else if (session != 0) needDecoder = true
    }

    // ---------- Ввод ----------

    /** Указатель в точку экрана ноутбука (0..1). Без подтверждения: следующее движение заменит потерянное. */
    fun move(x: Float, y: Float) {
        pointerX = x
        pointerY = y
        input(Wire.IN_MOVE, x, y, 0, reliable = false)
    }

    fun button(code: Int, down: Boolean) =
        input(if (down) Wire.IN_BUTTON_DOWN else Wire.IN_BUTTON_UP, pointerX, pointerY, code, reliable = true)

    fun click(code: Int) {
        button(code, true)
        button(code, false)
    }

    /** Прокрутка колёсиком, в шагах: y > 0 - вниз, x > 0 - вправо. */
    fun scroll(dx: Int, dy: Int) = input(Wire.IN_SCROLL, dx.toFloat(), dy.toFloat(), 0, reliable = true)

    /** Клавиша ноутбука по keysym X11: нажата или отпущена. */
    fun key(keysym: Int, down: Boolean) =
        input(if (down) Wire.IN_KEY_DOWN else Wire.IN_KEY_UP, Float.NaN, Float.NaN, keysym, reliable = true)

    /** Нажать и отпустить клавишу, держа модификаторы (Ctrl, Alt, Super). */
    fun tap(keysym: Int, modifiers: Collection<Int> = emptyList()) {
        modifiers.forEach { key(it, true) }
        key(keysym, true)
        key(keysym, false)
        modifiers.reversed().forEach { key(it, false) }
    }

    /** Знак текста (код Unicode): раскладку ноутбук выбирает сам. */
    fun text(codePoint: Int) = input(Wire.IN_TEXT, Float.NaN, Float.NaN, codePoint, reliable = true)

    @Synchronized
    private fun input(kind: Int, x: Float, y: Float, code: Int, reliable: Boolean) {
        if (session == 0) return
        val b = Wire.header(Wire.T_INPUT, session)
        val seq = if (reliable) inputSeq++ else 0
        b.put(kind.toByte())
        b.putInt(seq)
        b.putFloat(x)
        b.putFloat(y)
        b.putInt(code)
        val bytes = b.array().copyOf(b.position())
        outbox.offer(bytes)
        inputsSent++
        if (reliable) pendingInput[seq] = bytes to SystemClock.elapsedRealtime()
    }

    // ---------- Сеть ----------

    private fun sendHeader(kind: Int, body: (ByteBuffer) -> Unit = {}) {
        val b = Wire.header(kind, session)
        body(b)
        sendBytes(b.array().copyOf(b.position()))
    }

    private fun sendBytes(bytes: ByteArray) {
        val to = laptop ?: return
        runCatching { socket?.send(DatagramPacket(bytes, bytes.size, to)) }
    }

    private fun sendLoop() {
        while (running) {
            val bytes = runCatching { outbox.poll(100, TimeUnit.MILLISECONDS) }.getOrNull() ?: continue
            sendBytes(bytes)
        }
    }

    private fun receiveLoop() {
        val s = runCatching { DatagramSocket(Wire.PORT).apply { receiveBufferSize = 4 shl 20 } }.getOrElse {
            listener.onEnded("порт ${Wire.PORT} занят")
            return
        }
        socket = s
        val buf = ByteArray(2048)
        val packet = DatagramPacket(buf, buf.size)
        while (running) {
            try {
                s.receive(packet)
            } catch (e: Exception) {
                break
            }
            val bb = ByteBuffer.wrap(buf, 0, packet.length).order(ByteOrder.LITTLE_ENDIAN)
            if (packet.length < Wire.HEADER || bb.get(0).toInt() != Wire.MAGIC || bb.get(1).toInt() != Wire.VERSION) continue
            val kind = bb.get(2).toInt()
            val flags = bb.get(3).toInt()
            val sess = bb.getInt(4)
            if (kind == Wire.T_HELLO) {
                // Время пакета - до номера сеанса: иначе таймер может увидеть новый сеанс
                // со старым временем и закрыть его как «ноутбук не отвечает».
                lastPacketAt = SystemClock.elapsedRealtime()
                if (sess != session) onHello(sess, packet.socketAddress, bb)
                val ack = Wire.header(Wire.T_HELLO_ACK, session)
                ack.put(buf, Wire.HEADER, 6)
                sendBytes(ack.array().copyOf(ack.position()))
                continue
            }
            if (sess != session || session == 0) continue
            lastPacketAt = SystemClock.elapsedRealtime()
            when (kind) {
                Wire.T_VIDEO, Wire.T_PARITY -> onVideo(kind, flags, bb, packet.length)
                Wire.T_INPUT_ACK -> pendingInput.remove(bb.getInt(Wire.HEADER))
                Wire.T_BYE -> endSession("показ остановлен на ноутбуке")
                Wire.T_ALIVE -> if (packet.length >= Wire.HEADER + 4) onAlive(bb.getInt(Wire.HEADER))
            }
        }
    }

    private fun onHello(sess: Int, from: SocketAddress, bb: ByteBuffer) {
        session = sess
        laptop = from
        videoW = bb.getShort(Wire.HEADER + 6).toInt() and 0xffff
        videoH = bb.getShort(Wire.HEADER + 8).toInt() and 0xffff
        codecId = bb.get(Wire.HEADER + 10).toInt()
        frames.clear()
        lastDelivered = -1
        waitingKeyframe = true
        firstFrameShown = false
        synchronized(this) {
            pendingInput.clear()
            inputSeq = 1
        }
        pointerX = Float.NaN
        pointerY = Float.NaN
        Log.i(TAG, "сеанс ${Integer.toHexString(sess)}: ${videoW}x$videoH, кодек ${if (codecId == 2) "H.265" else "H.264"}")
        listener.onSession(videoW, videoH)
        needDecoder = true
    }

    /**
     * Ноутбук на связи, экран у него стоит (кадров нет). Если последний отправленный кадр
     * так и не собрался, картинка устарела: просим ключевой кадр.
     */
    private fun onAlive(lastSent: Int) {
        if (lastSent <= lastDelivered) return
        waitingKeyframe = true
        val now = SystemClock.elapsedRealtime()
        if (now - lastKeyRequest > 200) {
            sendHeader(Wire.T_KEYFRAME)
            keyRequests++
            lastKeyRequest = now
        }
    }

    private fun endSession(reason: String) {
        session = 0
        laptop = null
        releaseDecoder()
        listener.onEnded(reason)
    }

    private fun ensureDecoder(): MediaCodec? {
        if (!needDecoder) return decoder
        val s = surface ?: return null
        needDecoder = false
        releaseDecoder()
        val mime = if (codecId == 2) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val format = MediaFormat.createVideoFormat(mime, videoW, videoH)
        if (Build.VERSION.SDK_INT >= 30) format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        format.setInteger(MediaFormat.KEY_PRIORITY, 0)
        return runCatching {
            MediaCodec.createDecoderByType(mime).apply {
                configure(format, s, null, 0)
                start()
            }
        }.onFailure { Log.e(TAG, "декодер не запустился", it) }.getOrNull().also {
            decoder = it
            waitingKeyframe = true
            decodersMade++
            Log.i(TAG, "декодер создан (${decodersMade}-й раз): ${it?.name}")
        }
    }

    private fun releaseDecoder() {
        val d = decoder ?: return
        decoder = null
        runCatching { d.stop() }
        runCatching { d.release() }
    }

    private fun onVideo(kind: Int, flags: Int, bb: ByteBuffer, length: Int) {
        packetsRx++
        val frameId = bb.getInt(Wire.HEADER)
        val index = bb.getShort(Wire.HEADER + 4).toInt() and 0xffff
        val dataCount = bb.getShort(Wire.HEADER + 6).toInt() and 0xffff
        val parityCount = bb.getShort(Wire.HEADER + 8).toInt() and 0xffff
        val frameLen = bb.getInt(Wire.HEADER + 10)
        if (frameId <= lastDelivered || dataCount == 0) {
            latePackets++
            return
        }
        val f = frames.getOrPut(frameId) { Frame(dataCount, parityCount, frameLen, flags and Wire.F_KEYFRAME != 0) }
        if (f.done) return
        val payload = bb.array().copyOfRange(Wire.VIDEO_HEADER, length)
        if (kind == Wire.T_VIDEO) {
            if (index < dataCount) f.data[index] = payload
        } else if (index - dataCount in 0 until f.parity.size) {
            f.parity[index - dataCount] = payload
        }
        val (au, rec) = f.tryComplete() ?: return
        f.done = true
        recovered += rec
        framesRx++
        deliver(frameId, f.keyframe, au)
        frames.keys.removeAll { it <= frameId - 60 }
    }

    /** Кадр сразу в декодер. Пропуск номера - потеря: ждём ключевой кадр и просим его. */
    private fun deliver(frameId: Int, keyframe: Boolean, au: ByteArray) {
        if (lastDelivered >= 0 && frameId != lastDelivered + 1) {
            dropped += frameId - lastDelivered - 1
            waitingKeyframe = true
        }
        lastDelivered = frameId
        val codec = ensureDecoder()
        if (codec == null || (waitingKeyframe && !keyframe)) {
            skippedWaitingKey++
            val now = SystemClock.elapsedRealtime()
            if (now - lastKeyRequest > 200) {
                sendHeader(Wire.T_KEYFRAME)
                keyRequests++
                lastKeyRequest = now
            }
            return
        }
        waitingKeyframe = false
        val index = runCatching { codec.dequeueInputBuffer(10_000) }.getOrDefault(-1)
        if (index < 0) {
            inputBusy++
            waitingKeyframe = true
            return
        }
        runCatching {
            codec.getInputBuffer(index)?.apply {
                clear()
                put(au)
            }
            val pts = frameId.toLong() * 1000
            queuedAt[pts] = SystemClock.elapsedRealtimeNanos()
            codec.queueInputBuffer(index, 0, au.size, pts, if (keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0)
        }
    }

    private fun outputLoop() {
        val info = MediaCodec.BufferInfo()
        while (running) {
            val codec = decoder
            if (codec == null) {
                Thread.sleep(5)
                continue
            }
            val index = runCatching { codec.dequeueOutputBuffer(info, 10_000) }.getOrDefault(-1)
            if (index < 0) continue
            queuedAt.remove(info.presentationTimeUs)?.let { decodeMs.add((SystemClock.elapsedRealtimeNanos() - it) / 1e6) }
            runCatching { codec.releaseOutputBuffer(index, true) }
            rendered++
            if (!firstFrameShown) {
                firstFrameShown = true
                listener.onFirstFrame()
            }
        }
    }

    private fun timerLoop() {
        var lastFeedback = 0L
        var lastStats = 0L
        var renderedAtStats = 0
        while (running) {
            Thread.sleep(10)
            val now = SystemClock.elapsedRealtime()
            if (session == 0 || lastPacketAt == 0L) continue
            if (now - lastPacketAt > 5000) {
                endSession("ноутбук не отвечает")
                continue
            }
            if (now - lastFeedback >= 100) {
                lastFeedback = now
                val d = median(decodeMs, 30)
                sendHeader(Wire.T_FEEDBACK) {
                    it.putInt(framesRx); it.putInt(packetsRx); it.putInt(0); it.putInt(recovered); it.putInt(dropped)
                    it.putInt((d * 10).toInt()); it.putInt(0)
                }
            }
            // Неподтверждённое - повторить, старое первым: ноутбук ждёт его, чтобы выполнить следующее.
            // Не больше 24 пакетов за раз, чтобы при плохой сети не забить её повторами.
            var resent = 0
            for (seq in pendingInput.keys.sorted()) {
                val entry = pendingInput[seq] ?: continue
                if (now - entry.second < 60) continue
                sendBytes(entry.first)
                pendingInput[seq] = entry.first to now
                if (++resent >= 24) break
            }
            if (now - lastStats >= 1000) {
                val fps = (rendered - renderedAtStats) * 1000.0 / maxOf(1L, now - lastStats)
                renderedAtStats = rendered
                lastStats = now
                listener.onStats(fps, median(decodeMs, 60))
                Log.d(TAG, "за секунду: показано ${"%.0f".format(fps)}, собрано всего $framesRx, пропусков $dropped, " +
                    "ждали ключевой $skippedWaitingKey, декодер занят $inputBusy, просьб о ключевом $keyRequests, декодеров $decodersMade, " +
                    "пакетов $packetsRx, опоздавших $latePackets, ввода отправлено $inputsSent")
            }
        }
    }

    private fun median(list: MutableList<Double>, last: Int): Double =
        synchronized(list) { list.takeLast(last).sorted().let { if (it.isEmpty()) 0.0 else it[it.size / 2] } }

    private companion object {
        const val TAG = "WS-RX"
    }
}

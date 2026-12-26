package io.github.just05me.windowshare.net

import android.content.Context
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
import java.security.SecureRandom
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

/**
 * Приём экрана ноутбука по протоколу window_share v2 и отправка ввода.
 *
 * Сеанс начинает ноутбук: присылает HELLO на UDP-порт 8791. Телефон пускает только
 * привязанные ноутбуки: HELLO несёт первое сообщение Noise KK, телефон отвечает вторым,
 * и дальше все пакеты зашифрованы ключами сеанса (Secure.kt). Новый сеанс становится
 * текущим только с первым подлинным пакетом ноутбука: повтор чужого HELLO его не собьёт.
 *
 * Привязка нового ноутбука - по шестизначному коду (desktop/src/pairing.rs): телефон
 * показывает код, человек сверяет его с ноутбуком и подтверждает.
 *
 * Кадры собираются из пакетов и сразу уходят в аппаратный декодер, который рисует прямо
 * на поверхность экрана: буфера против неравномерности сети нет, задержка не копится.
 * Если кадр не собрался, телефон просит ключевой кадр и до него показывает последний целый.
 */
class Receiver(private val context: Context, private val deviceName: String, private val listener: Listener) {
    interface Listener {
        fun onSession(width: Int, height: Int, laptop: String)
        fun onFirstFrame()
        fun onStats(fps: Double, decodeMs: Double)
        fun onEnded(reason: String)
        /** Ноутбук просит привязку: код для сверки. */
        fun onPairCode(laptop: String, code: String)
        fun onPairLaptopAccepted()
        fun onPaired(laptop: String)
        fun onPairFailed(reason: String)
    }

    /** Сеанс с ноутбуком: ключи, адрес, ответ на HELLO (для повторов). */
    private class Session(
        val id: Int,
        val link: Link,
        val laptop: SocketAddress,
        val ack: ByteArray,
        val width: Int,
        val height: Int,
        val codec: Int,
        val name: String,
    )

    /** Попытка привязки (одна за раз). */
    private class Pairing(
        val attempt: Int,
        val laptop: SocketAddress,
        val laptopKey: ByteArray,
        val laptopName: String,
        val nonce: ByteArray,
        val commitReply: ByteArray,
    ) {
        var revealReply: ByteArray? = null
        var code: String? = null
        @Volatile var mine = 0
        var laptopDecision = 0
        var finished = false
    }

    @Volatile private var running = false
    @Volatile private var socket: DatagramSocket? = null
    @Volatile private var current: Session? = null
    @Volatile private var pending: Session? = null
    @Volatile private var pairing: Pairing? = null
    private lateinit var identity: Identity
    @Volatile private var lastPacketAt = 0L
    @Volatile private var decoder: MediaCodec? = null
    @Volatile private var surface: Surface? = null
    @Volatile private var needDecoder = false
    @Volatile private var firstFrameShown = false
    private val random = SecureRandom()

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
    @Volatile private var rejected = 0
    private val queuedAt = ConcurrentHashMap<Long, Long>()
    private val decodeMs = java.util.Collections.synchronizedList(mutableListOf<Double>())

    // Ввод из потока интерфейса: Android запрещает сеть в главном потоке, поэтому шлёт отдельный поток.
    // Хранится открытым и шифруется при каждой отправке: у повтора должен быть новый номер пакета.
    private class Outgoing(val session: Int, val body: ByteArray)
    private val outbox = LinkedBlockingQueue<Outgoing>()

    // Надёжный ввод: номер → (тело, время последней отправки). Номера свои в каждом сеансе,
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
            sendSealed(Wire.T_BYE, ByteArray(0))
            socket?.close()
        }
    }

    /** Поверхность для картинки появилась или пропала (экран свернули). */
    fun setSurface(s: Surface?) {
        surface = s
        if (s == null) releaseDecoder() else if (current != null) needDecoder = true
    }

    /** Решение человека о привязке: код совпал или нет. */
    fun confirmPairing(accept: Boolean) {
        pairing?.mine = if (accept) 1 else 2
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
        val s = current ?: return
        val seq = if (reliable) inputSeq++ else 0
        val body = ByteBuffer.allocate(17).order(ByteOrder.LITTLE_ENDIAN)
            .put(kind.toByte()).putInt(seq).putFloat(x).putFloat(y).putInt(code).array()
        outbox.offer(Outgoing(s.id, body))
        inputsSent++
        if (reliable) pendingInput[seq] = body to SystemClock.elapsedRealtime()
    }

    // ---------- Сеть ----------

    /** Зашифровать и отправить в текущий сеанс. */
    private fun sendSealed(kind: Int, body: ByteArray, onlySession: Int? = null) {
        val s = current ?: return
        if (onlySession != null && onlySession != s.id) return
        sendBytes(s.link.seal(kind, 0, s.id, body), s.laptop)
    }

    private fun sendBytes(bytes: ByteArray, to: SocketAddress) {
        runCatching { socket?.send(DatagramPacket(bytes, bytes.size, to)) }
    }

    private fun plain(kind: Int, id: Int, body: ByteArray): ByteArray =
        Wire.header(kind, id).put(body).let { it.array().copyOf(it.position()) }

    private fun sendLoop() {
        while (running) {
            val out = runCatching { outbox.poll(100, TimeUnit.MILLISECONDS) }.getOrNull() ?: continue
            sendSealed(Wire.T_INPUT, out.body, onlySession = out.session)
        }
    }

    private fun receiveLoop() {
        identity = Identity.load(context)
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
            val length = packet.length
            if (length < Wire.HEADER || buf[0].toInt() != Wire.MAGIC || buf[1].toInt() != Wire.VERSION) continue
            val kind = buf[2].toInt() and 0xff
            val bb = ByteBuffer.wrap(buf, 0, length).order(ByteOrder.LITTLE_ENDIAN)
            val id = bb.getInt(4)
            when (kind) {
                Wire.T_HELLO -> onHello(id, packet.socketAddress, buf, length)
                in Wire.T_PAIR_HELLO..Wire.T_PAIR_CONFIRM -> onPairing(kind, id, packet.socketAddress, buf.copyOfRange(Wire.HEADER, length))
                else -> {
                    val cur = current
                    val pend = pending
                    val session = when (id) {
                        cur?.id -> cur
                        pend?.id -> pend
                        else -> null
                    } ?: continue
                    val opened = session.link.open(buf, length)
                    if (opened == null) {
                        rejected++
                        continue
                    }
                    if (session === pend) promote(session)
                    lastPacketAt = SystemClock.elapsedRealtime()
                    when (opened.kind) {
                        Wire.T_VIDEO, Wire.T_PARITY -> onVideo(opened.kind, opened.flags, opened.body)
                        Wire.T_INPUT_ACK -> if (opened.body.size >= 4) pendingInput.remove(le32(opened.body, 0))
                        Wire.T_BYE -> endSession("показ остановлен на ноутбуке")
                        Wire.T_ALIVE -> if (opened.body.size >= 4) onAlive(le32(opened.body, 0))
                    }
                }
            }
        }
    }

    private fun le32(b: ByteArray, at: Int): Int =
        (b[at].toInt() and 0xff) or ((b[at + 1].toInt() and 0xff) shl 8) or
            ((b[at + 2].toInt() and 0xff) shl 16) or ((b[at + 3].toInt() and 0xff) shl 24)

    private fun le16(b: ByteArray, at: Int): Int = (b[at].toInt() and 0xff) or ((b[at + 1].toInt() and 0xff) shl 8)

    /** HELLO: отпечаток ключа ноутбука и первое сообщение Noise KK. */
    private fun onHello(id: Int, from: SocketAddress, buf: ByteArray, length: Int) {
        // Повтор HELLO (наш ответ потерялся): тот же ответ, без нового рукопожатия.
        current?.takeIf { it.id == id }?.let { sendBytes(it.ack, from); return }
        pending?.takeIf { it.id == id }?.let { sendBytes(it.ack, from); return }
        if (length < Wire.HEADER + 8 + 48) return
        val laptop = Laptops.find(context, buf.copyOfRange(Wire.HEADER, Wire.HEADER + 8))
        if (laptop == null) {
            Log.i(TAG, "HELLO от непривязанного ноутбука: жду привязку")
            return
        }
        val noise = NoiseResponder(identity.private, identity.public, laptop.public)
        val payload = noise.readFirst(buf.copyOfRange(Wire.HEADER + 8, length))
        if (payload == null || payload.size < 5) {
            rejected++
            Log.w(TAG, "HELLO с неверным ключом от «${laptop.name}»: отброшен")
            return
        }
        val (reply, link) = noise.writeSecond(ByteArray(0))
        val session = Session(
            id = id,
            link = link,
            laptop = from,
            ack = plain(Wire.T_HELLO_ACK, id, reply),
            width = le16(payload, 0),
            height = le16(payload, 2),
            codec = payload[4].toInt(),
            name = laptop.name,
        )
        pending = session
        sendBytes(session.ack, from)
    }

    /** Первый подлинный пакет нового сеанса: он становится текущим. */
    private fun promote(s: Session) {
        pending = null
        current = s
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
        Log.i(TAG, "сеанс ${Integer.toHexString(s.id)} с «${s.name}»: ${s.width}x${s.height}, кодек ${if (s.codec == 2) "H.265" else "H.264"}, зашифрован")
        listener.onSession(s.width, s.height, s.name)
        needDecoder = true
    }

    private fun onPairing(kind: Int, attempt: Int, from: SocketAddress, body: ByteArray) {
        when (kind) {
            Wire.T_PAIR_HELLO -> {
                pairing?.takeIf { it.attempt == attempt }?.let { sendBytes(it.commitReply, from); return }
                if (body.size < 32) return
                val laptopKey = body.copyOf(32)
                val name = String(body, 32, body.size - 32, Charsets.UTF_8).trim().ifEmpty { "Ноутбук" }
                val nonce = ByteArray(16).also { random.nextBytes(it) }
                val promise = Secure.pairCommit(identity.public, laptopKey, nonce)
                val reply = plain(Wire.T_PAIR_COMMIT, attempt, identity.public + promise + deviceName.toByteArray())
                pairing = Pairing(attempt, from, laptopKey, name, nonce, reply)
                sendBytes(reply, from)
            }
            Wire.T_PAIR_NONCE -> {
                val p = pairing?.takeIf { it.attempt == attempt } ?: return
                if (p.revealReply == null) {
                    if (body.size < 16) return
                    val code = Secure.pairCode(p.laptopKey, identity.public, body.copyOf(16), p.nonce)
                    p.code = code
                    p.revealReply = plain(Wire.T_PAIR_REVEAL, attempt, p.nonce)
                    listener.onPairCode(p.laptopName, code)
                }
                sendBytes(p.revealReply!!, from)
            }
            Wire.T_PAIR_CONFIRM -> {
                val p = pairing?.takeIf { it.attempt == attempt && it.code != null } ?: return
                val theirs = body.firstOrNull()?.toInt() ?: 0
                if (theirs != p.laptopDecision) {
                    p.laptopDecision = theirs
                    if (theirs == 1) listener.onPairLaptopAccepted()
                    if (theirs == 2 && !p.finished) {
                        p.finished = true
                        pairing = null
                        listener.onPairFailed("на ноутбуке нажали «Отмена»")
                        return
                    }
                }
                sendBytes(plain(Wire.T_PAIR_CONFIRM, attempt, byteArrayOf(p.mine.toByte())), from)
                if (p.mine == 1 && theirs == 1 && !p.finished) {
                    p.finished = true
                    Laptops.add(context, Laptop(p.laptopKey, p.laptopName))
                    Log.i(TAG, "привязан ноутбук «${p.laptopName}» (${Secure.hex(Secure.keyId(p.laptopKey))})")
                    listener.onPaired(p.laptopName)
                }
            }
        }
    }

    /**
     * Ноутбук на связи, экран у него стоит (кадров нет). Если последний отправленный кадр
     * так и не собрался, картинка устарела: просим ключевой кадр.
     */
    private fun onAlive(lastSent: Int) {
        if (lastSent == -1 || lastSent <= lastDelivered) return
        waitingKeyframe = true
        requestKeyframe()
    }

    private fun requestKeyframe() {
        val now = SystemClock.elapsedRealtime()
        if (now - lastKeyRequest > 200) {
            sendSealed(Wire.T_KEYFRAME, ByteArray(0))
            keyRequests++
            lastKeyRequest = now
        }
    }

    private fun endSession(reason: String) {
        current = null
        releaseDecoder()
        listener.onEnded(reason)
    }

    private fun ensureDecoder(): MediaCodec? {
        if (!needDecoder) return decoder
        val s = surface ?: return null
        val session = current ?: return null
        needDecoder = false
        releaseDecoder()
        val mime = if (session.codec == 2) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        val format = MediaFormat.createVideoFormat(mime, session.width, session.height)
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

    /** Тело видеопакета: заголовок видео (18 байт) и данные. */
    private fun onVideo(kind: Int, flags: Int, body: ByteArray) {
        packetsRx++
        if (body.size < 18) return
        val frameId = le32(body, 0)
        val index = le16(body, 4)
        val dataCount = le16(body, 6)
        val parityCount = le16(body, 8)
        val frameLen = le32(body, 10)
        if (frameId <= lastDelivered || dataCount == 0) {
            latePackets++
            return
        }
        val f = frames.getOrPut(frameId) { Frame(dataCount, parityCount, frameLen, flags and Wire.F_KEYFRAME != 0) }
        if (f.done) return
        val payload = body.copyOfRange(18, body.size)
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
            requestKeyframe()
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
            if (current == null || lastPacketAt == 0L) continue
            if (now - lastPacketAt > 5000) {
                endSession("ноутбук не отвечает")
                continue
            }
            if (now - lastFeedback >= 100) {
                lastFeedback = now
                val d = median(decodeMs, 30)
                val body = ByteBuffer.allocate(28).order(ByteOrder.LITTLE_ENDIAN)
                    .putInt(framesRx).putInt(packetsRx).putInt(0).putInt(recovered).putInt(dropped)
                    .putInt((d * 10).toInt()).putInt(0).array()
                sendSealed(Wire.T_FEEDBACK, body)
            }
            // Неподтверждённое - повторить, старое первым: ноутбук ждёт его, чтобы выполнить следующее.
            // Не больше 24 пакетов за раз, чтобы при плохой сети не забить её повторами.
            var resent = 0
            for (seq in pendingInput.keys.sorted()) {
                val entry = pendingInput[seq] ?: continue
                if (now - entry.second < 60) continue
                sendSealed(Wire.T_INPUT, entry.first)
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
                    "пакетов $packetsRx, опоздавших $latePackets, отброшено подделок $rejected, ввода отправлено $inputsSent")
            }
        }
    }

    private fun median(list: MutableList<Double>, last: Int): Double =
        synchronized(list) { list.takeLast(last).sorted().let { if (it.isEmpty()) 0.0 else it[it.size / 2] } }

    private companion object {
        const val TAG = "WS-RX"
    }
}

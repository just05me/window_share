package io.github.just05me.windowshare.p2

import android.app.Activity
import android.graphics.Color
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.Gravity
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowInsets
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.TextView
import org.json.JSONObject
import org.webrtc.DataChannel
import org.webrtc.DefaultVideoDecoderFactory
import org.webrtc.DefaultVideoEncoderFactory
import org.webrtc.EglBase
import org.webrtc.IceCandidate
import org.webrtc.MediaConstraints
import org.webrtc.MediaStream
import org.webrtc.PeerConnection
import org.webrtc.PeerConnectionFactory
import org.webrtc.RendererCommon
import org.webrtc.RtpTransceiver
import org.webrtc.SdpObserver
import org.webrtc.SessionDescription
import org.webrtc.SurfaceViewRenderer
import org.webrtc.VideoFrame
import org.webrtc.VideoSink
import org.webrtc.VideoTrack
import java.io.BufferedWriter
import java.net.InetSocketAddress
import java.net.Socket
import java.nio.ByteBuffer
import java.util.concurrent.Executors
import kotlin.concurrent.thread

private const val TAG = "WS-P2"

/**
 * П2: видео с ноутбука по WebRTC, аппаратный декодер телефона и замер отклика.
 * Есть только в отладочной сборке.
 *
 * На ноутбуке: `window-share p2-serve` (печатает ключ), затем
 *   adb reverse tcp:8790 tcp:8790
 *   adb shell am start -n io.github.just05me.windowshare/.p2.P2Activity --es token КЛЮЧ
 *
 * Замер: телефон шлёт «probe» по каналу данных, окно на ноутбуке меняет цвет
 * середины экрана, телефон ловит смену цвета в декодированном кадре.
 * Время считается от отправки до кадра, переданного на показ.
 */
class P2Activity : Activity() {
    private lateinit var egl: EglBase
    private lateinit var renderer: SurfaceViewRenderer
    private lateinit var overlay: TextView
    private val main = Handler(Looper.getMainLooper())
    private val probe = ProbeSink()
    private var factory: PeerConnectionFactory? = null
    private var pc: PeerConnection? = null
    @Volatile private var dataChannel: DataChannel? = null
    private var signaling: Signaling? = null
    private val mids = mutableListOf<String>()
    @Volatile private var stateText = "подключение"
    @Volatile private var statsText = ""
    @Volatile private var probeText = ""
    private var probesStarted = false
    @Volatile private var lastProbeSentAt = 0L
    private val channelRtts = java.util.Collections.synchronizedList(mutableListOf<Double>())
    private var prev = StatsSnapshot()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        egl = EglBase.create()
        renderer = SurfaceViewRenderer(this)
        overlay = TextView(this).apply {
            setTextColor(Color.YELLOW)
            setBackgroundColor(0x99000000.toInt())
            textSize = 11f
            setPadding(16, 8, 16, 8)
        }
        val root = FrameLayout(this)
        root.setBackgroundColor(Color.BLACK)
        // WRAP_CONTENT, а не MATCH_PARENT: тогда SurfaceViewRenderer сам подгоняет размер
        // под пропорции видео и показывает кадр целиком. При MATCH_PARENT он растягивает
        // кадр 16:9 на экран 20:9 и обрезает верх и низ.
        root.addView(renderer, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.CENTER))
        root.addView(overlay, FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.TOP or Gravity.START))
        setContentView(root)
        window.insetsController?.hide(WindowInsets.Type.systemBars())
        renderer.init(egl.eglBaseContext, null)
        renderer.setScalingType(RendererCommon.ScalingType.SCALE_ASPECT_FIT)

        val host = intent.getStringExtra("host") ?: "127.0.0.1"
        val port = intent.getIntExtra("port", 8790)
        val token = intent.getStringExtra("token")
        if (token == null) {
            show("нет ключа: запустите с --es token КЛЮЧ")
            return
        }
        initWebRtc()
        signaling = Signaling(host, port, token, ::onSignal) { reason -> setState("соединение закрыто: $reason") }
            .also { it.start() }
        main.postDelayed(::pollStats, 2000)
    }

    override fun onDestroy() {
        main.removeCallbacksAndMessages(null)
        signaling?.close()
        dataChannel?.dispose()
        pc?.dispose()
        factory?.dispose()
        renderer.release()
        egl.release()
        super.onDestroy()
    }

    private fun initWebRtc() {
        PeerConnectionFactory.initialize(
            PeerConnectionFactory.InitializationOptions.builder(applicationContext).createInitializationOptions(),
        )
        val f = PeerConnectionFactory.builder()
            .setVideoDecoderFactory(DefaultVideoDecoderFactory(egl.eglBaseContext))
            .setVideoEncoderFactory(DefaultVideoEncoderFactory(egl.eglBaseContext, true, true))
            .createPeerConnectionFactory()
        factory = f
        val config = PeerConnection.RTCConfiguration(emptyList()).apply {
            sdpSemantics = PeerConnection.SdpSemantics.UNIFIED_PLAN
            bundlePolicy = PeerConnection.BundlePolicy.MAXBUNDLE
            rtcpMuxPolicy = PeerConnection.RtcpMuxPolicy.REQUIRE
        }
        pc = f.createPeerConnection(config, observer)
    }

    private val observer = object : PeerConnection.Observer {
        override fun onSignalingChange(state: PeerConnection.SignalingState) {}
        override fun onIceConnectionChange(state: PeerConnection.IceConnectionState) = setState("ICE: $state")
        override fun onIceConnectionReceivingChange(receiving: Boolean) {}
        override fun onIceGatheringChange(state: PeerConnection.IceGatheringState) {}
        override fun onIceCandidate(candidate: IceCandidate) {
            signaling?.send(
                JSONObject().put("type", "ice").put("sdpMLineIndex", candidate.sdpMLineIndex).put("candidate", candidate.sdp),
            )
        }
        override fun onIceCandidatesRemoved(candidates: Array<out IceCandidate>) {}
        override fun onAddStream(stream: MediaStream) {}
        override fun onRemoveStream(stream: MediaStream) {}
        override fun onDataChannel(channel: DataChannel) {
            dataChannel = channel
            channel.registerObserver(object : DataChannel.Observer {
                override fun onBufferedAmountChange(previousAmount: Long) {}
                override fun onStateChange() {}
                override fun onMessage(buffer: DataChannel.Buffer) {
                    val bytes = ByteArray(buffer.data.remaining())
                    buffer.data.get(bytes)
                    val sent = lastProbeSentAt
                    // Ноутбук отвечает «pong» сразу: так видно время пути по каналу данных туда и обратно.
                    if (String(bytes) == "pong" && sent != 0L) {
                        channelRtts.add((SystemClock.elapsedRealtimeNanos() - sent) / 1e6)
                    }
                }
            })
            log("канал данных: ${channel.label()}")
        }
        override fun onRenegotiationNeeded() {}
        override fun onTrack(transceiver: RtpTransceiver) {
            val track = transceiver.receiver.track() as? VideoTrack ?: return
            track.addSink(renderer)
            track.addSink(probe)
            log("видеодорожка получена")
        }
    }

    private fun onSignal(msg: JSONObject) {
        when (msg.optString("type")) {
            "offer" -> {
                val sdp = msg.getString("sdp")
                mids.clear()
                sdp.lineSequence().filter { it.startsWith("a=mid:") }.forEach { mids.add(it.removePrefix("a=mid:").trim()) }
                val conn = pc ?: return
                conn.setRemoteDescription(
                    Sdp("установка предложения") {
                        conn.createAnswer(
                            Sdp("создание ответа", onCreate = { answer ->
                                conn.setLocalDescription(Sdp("установка ответа") {}, answer)
                                signaling?.send(JSONObject().put("type", "answer").put("sdp", answer.description))
                                setState("ответ отправлен")
                            }),
                            MediaConstraints(),
                        )
                    },
                    SessionDescription(SessionDescription.Type.OFFER, sdp),
                )
            }
            "ice" -> {
                val index = msg.getInt("sdpMLineIndex")
                pc?.addIceCandidate(IceCandidate(mids.getOrElse(index) { "" }, index, msg.getString("candidate")))
            }
            "error" -> setState("ошибка ноутбука: ${msg.optString("message")}")
        }
    }

    private fun pollStats() {
        val conn = pc ?: return
        conn.getStats { report ->
            val s = report.statsMap.values.firstOrNull { it.type == "inbound-rtp" && it.members["kind"] == "video" }
                ?: return@getStats
            val m = s.members
            fun num(key: String) = (m[key] as? Number)?.toDouble() ?: 0.0
            val now = StatsSnapshot(
                framesDecoded = num("framesDecoded"),
                decodeTime = num("totalDecodeTime"),
                jitterDelay = num("jitterBufferDelay"),
                jitterCount = num("jitterBufferEmittedCount"),
            )
            val decodeMs = per(now.decodeTime - prev.decodeTime, now.framesDecoded - prev.framesDecoded)
            val jitterMs = per(now.jitterDelay - prev.jitterDelay, now.jitterCount - prev.jitterCount)
            prev = now
            statsText = String.format(
                "%s %dx%d, %.0f кадр/с, декод %.1f мс, буфер %.1f мс, сброшено %d, потеряно пакетов %d",
                m["decoderImplementation"] ?: "?", num("frameWidth").toInt(), num("frameHeight").toInt(),
                num("framesPerSecond"), decodeMs, jitterMs, num("framesDropped").toLong(), num("packetsLost").toLong(),
            )
            // Какой путь выбрал ICE: UDP или TCP, прямой или через посредника.
            val pair = report.statsMap.values.firstOrNull {
                it.type == "candidate-pair" && it.members["nominated"] == true && it.members["state"] == "succeeded"
            }
            val local = pair?.let { report.statsMap[it.members["localCandidateId"] as? String] }
            val remote = pair?.let { report.statsMap[it.members["remoteCandidateId"] as? String] }
            val path = if (pair == null) "путь: не выбран" else String.format(
                "путь: %s %s:%s -> %s %s:%s, RTT %.1f мс",
                local?.members?.get("protocol"), local?.members?.get("address"), local?.members?.get("port"),
                remote?.members?.get("protocol"), remote?.members?.get("address"), remote?.members?.get("port"),
                ((pair.members["currentRoundTripTime"] as? Number)?.toDouble() ?: 0.0) * 1000,
            )
            log("статистика: $statsText; ${probe.gapsSummary()}; $path")
            if (!probesStarted && probe.frames > 30) {
                probesStarted = true
                runProbes(intent.getIntExtra("probes", 40))
            }
            refresh()
        }
        main.postDelayed(::pollStats, 2000)
    }

    private fun per(total: Double, count: Double) = if (count > 0) total / count * 1000 else 0.0

    private fun runProbes(count: Int = 40) = thread(name = "ws-probes") {
        Thread.sleep(2000)
        val results = mutableListOf<Double>()
        var lost = 0
        for (i in 1..count) {
            val channel = dataChannel
            if (channel == null || channel.state() != DataChannel.State.OPEN) {
                probeText = "замер: канал данных не открыт"
                refresh()
                Thread.sleep(500)
                continue
            }
            probe.sampleRequested = true
            val t = SystemClock.elapsedRealtime()
            while (probe.sampleRequested && SystemClock.elapsedRealtime() - t < 1000) Thread.sleep(2)
            probe.expectWhite = probe.lastLuma < 128
            probe.pendingSince = SystemClock.elapsedRealtimeNanos()
            lastProbeSentAt = probe.pendingSince
            channel.send(DataChannel.Buffer(ByteBuffer.wrap("probe".toByteArray()), false))
            val start = SystemClock.elapsedRealtime()
            while (probe.pendingSince != 0L && SystemClock.elapsedRealtime() - start < 2000) Thread.sleep(1)
            if (probe.pendingSince != 0L) {
                probe.pendingSince = 0L
                lost++
            } else {
                results.add(probe.latencyMs)
            }
            probeText = "замер $i/$count: последний ${fmt(results.lastOrNull())} мс, медиана ${fmt(median(results))} мс, без ответа $lost"
            refresh()
            Thread.sleep(400L + (Math.random() * 300).toLong())
        }
        val sorted = results.sorted()
        val summary = if (sorted.isEmpty()) "нет результатов, без ответа $lost" else String.format(
            "отклик: n=%d, мин %.0f, медиана %.0f, p95 %.0f, макс %.0f мс, без ответа %d",
            sorted.size, sorted.first(), median(sorted), sorted[((sorted.size - 1) * 0.95).toInt()], sorted.last(), lost,
        )
        val rtt = synchronized(channelRtts) { median(channelRtts.toList()) }
        probeText = "ИТОГ $summary; канал данных туда-обратно: медиана ${fmt(rtt)} мс"
        log("ИТОГ $summary; канал данных туда-обратно: медиана ${fmt(rtt)} мс; все: ${sorted.joinToString(" ") { "%.0f".format(it) }}")
        refresh()
    }

    private fun median(values: List<Double>): Double? {
        if (values.isEmpty()) return null
        val s = values.sorted()
        return if (s.size % 2 == 1) s[s.size / 2] else (s[s.size / 2 - 1] + s[s.size / 2]) / 2
    }

    private fun fmt(v: Double?) = v?.let { "%.0f".format(it) } ?: "-"

    private fun setState(text: String) {
        stateText = text
        log(text)
        refresh()
    }

    private fun show(text: String) = main.post { overlay.text = text }

    private fun refresh() = show(listOf(stateText, statsText, probeText).filter { it.isNotEmpty() }.joinToString("\n"))

    private fun log(text: String) {
        Log.i(TAG, text)
        signaling?.send(JSONObject().put("type", "log").put("text", text))
    }
}

private data class StatsSnapshot(
    val framesDecoded: Double = 0.0,
    val decodeTime: Double = 0.0,
    val jitterDelay: Double = 0.0,
    val jitterCount: Double = 0.0,
)

/** Ловит смену цвета в середине кадра и считает интервалы между кадрами. */
private class ProbeSink : VideoSink {
    @Volatile var pendingSince = 0L
    @Volatile var expectWhite = false
    @Volatile var sampleRequested = false
    @Volatile var lastLuma = -1
    @Volatile var latencyMs = -1.0
    @Volatile var frames = 0L
    private var lastFrameAt = 0L
    private val gaps = mutableListOf<Double>()

    override fun onFrame(frame: VideoFrame) {
        val now = SystemClock.elapsedRealtimeNanos()
        frames++
        synchronized(gaps) {
            if (lastFrameAt != 0L) gaps.add((now - lastFrameAt) / 1e6)
        }
        lastFrameAt = now
        val pending = pendingSince
        if (pending == 0L && !sampleRequested) return
        val luma = centerLuma(frame) ?: return
        lastLuma = luma
        sampleRequested = false
        if (pending != 0L && (if (expectWhite) luma > 160 else luma < 96)) {
            latencyMs = (now - pending) / 1e6
            pendingSince = 0L
        }
    }

    /** Интервалы между кадрами с прошлого вызова: медиана и доля пауз длиннее 50 мс. */
    fun gapsSummary(): String {
        val copy = synchronized(gaps) { gaps.toList().also { gaps.clear() } }
        if (copy.isEmpty()) return "кадров нет"
        val s = copy.sorted()
        val long = copy.count { it > 50 }
        return String.format("интервал между кадрами: медиана %.1f мс, p95 %.1f мс, пауз > 50 мс: %d из %d",
            s[s.size / 2], s[((s.size - 1) * 0.95).toInt()], long, copy.size)
    }

    private fun centerLuma(frame: VideoFrame): Int? {
        val buffer = frame.buffer
        val size = 16
        val cropped = buffer.cropAndScale(
            buffer.width / 2 - size / 2, buffer.height / 2 - size / 2, size, size, size, size,
        )
        val i420 = cropped.toI420()
        cropped.release()
        if (i420 == null) return null
        val y = i420.dataY
        val stride = i420.strideY
        var sum = 0
        for (row in 0 until size) for (col in 0 until size) sum += y.get(row * stride + col).toInt() and 0xff
        i420.release()
        return sum / (size * size)
    }
}

/** Служебные сообщения: TCP, одна строка JSON на сообщение. */
private class Signaling(
    private val host: String,
    private val port: Int,
    private val token: String,
    private val onMessage: (JSONObject) -> Unit,
    private val onClosed: (String) -> Unit,
) {
    private val sender = Executors.newSingleThreadExecutor()
    @Volatile private var socket: Socket? = null
    @Volatile private var writer: BufferedWriter? = null

    fun start() = thread(name = "ws-signaling") {
        try {
            val s = Socket()
            s.tcpNoDelay = true
            s.connect(InetSocketAddress(host, port), 5000)
            socket = s
            writer = s.getOutputStream().bufferedWriter()
            send(JSONObject().put("type", "hello").put("token", token))
            s.getInputStream().bufferedReader().forEachLine { line ->
                runCatching { onMessage(JSONObject(line)) }.onFailure { Log.w(TAG, "сообщение: $it") }
            }
            onClosed("ноутбук закрыл соединение")
        } catch (e: Exception) {
            onClosed(e.toString())
        }
    }

    fun send(msg: JSONObject) {
        sender.execute {
            runCatching {
                writer?.apply {
                    write(msg.toString())
                    write("\n")
                    flush()
                }
            }
        }
    }

    fun close() {
        runCatching { socket?.close() }
        sender.shutdown()
    }
}

/** SdpObserver с понятными сообщениями об ошибках. */
private class Sdp(
    private val what: String,
    private val onCreate: (SessionDescription) -> Unit = {},
    private val onSet: () -> Unit = {},
) : SdpObserver {
    constructor(what: String, onSet: () -> Unit) : this(what, {}, onSet)

    override fun onCreateSuccess(desc: SessionDescription) = onCreate(desc)
    override fun onSetSuccess() = onSet()
    override fun onCreateFailure(error: String) { Log.e(TAG, "$what: $error") }
    override fun onSetFailure(error: String) { Log.e(TAG, "$what: $error") }
}

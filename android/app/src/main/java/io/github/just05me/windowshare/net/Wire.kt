package io.github.just05me.windowshare.net

import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Протокол window_share v2 поверх UDP (зашифрован, см. Secure.kt). Описание - desktop/src/proto.rs.
 * Пакет не больше 1200 байт, общий заголовок 8 байт: магия, версия, тип, флаги, сеанс.
 */
object Wire {
    const val MAGIC = 0x57
    const val VERSION = 2
    const val HEADER = 8
    const val VIDEO_HEADER = HEADER + 18
    /** Место под номер пакета и метку шифрования оставлено. */
    const val PAYLOAD = 1200 - VIDEO_HEADER - 24
    const val PORT = 8791
    const val SERVICE_TYPE = "_windowshare._udp"

    const val T_HELLO = 0x01
    const val T_HELLO_ACK = 0x02
    const val T_VIDEO = 0x10
    const val T_PARITY = 0x11
    const val T_FEEDBACK = 0x20
    const val T_KEYFRAME = 0x21
    const val T_ALIVE = 0x22
    const val T_PROBE = 0x30
    const val T_PONG = 0x31
    const val T_INPUT = 0x40
    const val T_INPUT_ACK = 0x41
    const val T_BYE = 0x50
    const val T_PAIR_HELLO = 0x60
    const val T_PAIR_COMMIT = 0x61
    const val T_PAIR_NONCE = 0x62
    const val T_PAIR_REVEAL = 0x63
    const val T_PAIR_CONFIRM = 0x64

    const val F_KEYFRAME = 0x01

    const val IN_MOVE = 1
    const val IN_BUTTON_DOWN = 2
    const val IN_BUTTON_UP = 3
    const val IN_SCROLL = 4
    const val IN_KEY_DOWN = 5
    const val IN_KEY_UP = 6
    const val IN_TEXT = 7

    const val BUTTON_LEFT = 1
    const val BUTTON_RIGHT = 2

    fun header(kind: Int, session: Int, flags: Int = 0): ByteBuffer =
        ByteBuffer.allocate(1200).order(ByteOrder.LITTLE_ENDIAN).apply {
            put(MAGIC.toByte())
            put(VERSION.toByte())
            put(kind.toByte())
            put(flags.toByte())
            putInt(session)
        }
}

/** Кадр из пакетов. Собирается, восстанавливая по одной потере на столбец чётности. */
class Frame(val dataCount: Int, parityCount: Int, val length: Int, val keyframe: Boolean) {
    val data = arrayOfNulls<ByteArray>(dataCount)
    val parity = arrayOfNulls<ByteArray>(parityCount)
    var done = false

    private fun size(i: Int) = if (i == dataCount - 1) length - i * Wire.PAYLOAD else Wire.PAYLOAD

    /** Возвращает собранный кадр и число восстановленных пакетов или null, если пакетов пока мало. */
    fun tryComplete(): Pair<ByteArray, Int>? {
        var recovered = 0
        val p = parity.size
        for (j in 0 until p) {
            val column = (j until dataCount step p)
            val missing = column.filter { data[it] == null }
            val par = parity[j]
            if (missing.size == 1 && par != null) {
                val out = par.copyOf()
                for (i in column) {
                    if (i == missing[0]) continue
                    val d = data[i]!!
                    for (k in d.indices) out[k] = (out[k].toInt() xor d[k].toInt()).toByte()
                }
                data[missing[0]] = out.copyOf(size(missing[0]))
                recovered++
            }
        }
        if (data.any { it == null }) return null
        val all = ByteArray(length)
        var off = 0
        for (d in data) {
            System.arraycopy(d!!, 0, all, off, d.size)
            off += d.size
        }
        return all to recovered
    }
}

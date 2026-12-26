package io.github.just05me.windowshare.net

import com.google.crypto.tink.subtle.X25519
import java.security.MessageDigest
import java.security.GeneralSecurityException
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.SecretKeySpec

/**
 * Шифрование протокола v2 (как desktop/src/crypto.rs).
 *
 * Каждый сеанс начинается рукопожатием Noise KK (Noise_KK_25519_ChaChaPoly_SHA256):
 * ноутбук начинает, телефон отвечает. Обе стороны доказывают, что у них ключи привязки,
 * и получают свежие ключи сеанса. Дальше каждый пакет - заголовок, номер u64 и тело,
 * зашифрованное ChaCha20-Poly1305; заголовок и номер защищены от подмены, повторы отбрасываются.
 */
object Secure {
    val PROLOGUE = "window_share v2".toByteArray()

    /** Имя схемы Noise: ровно 32 байта, поэтому без хеширования. */
    val PROTOCOL = "Noise_KK_25519_ChaChaPoly_SHA256".toByteArray()

    /** Номер пакета (8) и метка подлинности (16). */
    const val OVERHEAD = 24

    fun sha256(vararg parts: ByteArray): ByteArray =
        MessageDigest.getInstance("SHA-256").run { parts.forEach { update(it) }; digest() }

    fun hmac(key: ByteArray, data: ByteArray): ByteArray =
        Mac.getInstance("HmacSHA256").run { init(SecretKeySpec(key, "HmacSHA256")); doFinal(data) }

    /** HKDF из Noise: два выхода. */
    fun hkdf(chainingKey: ByteArray, input: ByteArray): Pair<ByteArray, ByteArray> {
        val temp = hmac(chainingKey, input)
        val first = hmac(temp, byteArrayOf(1))
        val second = hmac(temp, first + byteArrayOf(2))
        return first to second
    }

    private fun chacha(): Cipher =
        runCatching { Cipher.getInstance("ChaCha20-Poly1305") }.getOrElse { Cipher.getInstance("ChaCha20/Poly1305/NoPadding") }

    /** Номер для ChaCha20-Poly1305, как в Noise: 4 нулевых байта и счётчик little-endian. */
    fun nonce(n: Long): ByteArray = ByteArray(12).also { for (i in 0 until 8) it[4 + i] = (n ushr (8 * i)).toByte() }

    /**
     * Зашифровать или расшифровать; null - метка не сошлась (подделка или чужой ключ)
     * или пакет с уже встречавшимся номером (шифр не принимает тот же ключ и номер дважды).
     */
    fun aead(cipher: Cipher, encrypt: Boolean, key: ByteArray, n: Long, ad: ByteArray, data: ByteArray, offset: Int = 0, length: Int = data.size): ByteArray? =
        try {
            cipher.init(if (encrypt) Cipher.ENCRYPT_MODE else Cipher.DECRYPT_MODE, SecretKeySpec(key, "ChaCha20"), IvParameterSpec(nonce(n)))
            cipher.updateAAD(ad)
            cipher.doFinal(data, offset, length)
        } catch (e: GeneralSecurityException) {
            null
        }

    fun newCipher(): Cipher = chacha()

    /** Отпечаток открытого ключа: первые 8 байт SHA-256. */
    fun keyId(public: ByteArray): ByteArray = sha256(public).copyOf(8)

    fun hex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it) }

    fun unhex(text: String): ByteArray? {
        val s = text.trim()
        if (s.length % 2 != 0) return null
        return runCatching { ByteArray(s.length / 2) { s.substring(it * 2, it * 2 + 2).toInt(16).toByte() } }.getOrNull()
    }

    /** Обязательство телефона на его случайное число при привязке. */
    fun pairCommit(phone: ByteArray, laptop: ByteArray, phoneNonce: ByteArray): ByteArray =
        sha256("WS-PAIR-COMMIT".toByteArray(), phone, laptop, phoneNonce)

    /** Шестизначный код привязки: одинаковый на обоих экранах, если ключи никто не подменил. */
    fun pairCode(laptop: ByteArray, phone: ByteArray, laptopNonce: ByteArray, phoneNonce: ByteArray): String {
        val h = sha256("WS-PAIR-CODE".toByteArray(), laptop, phone, laptopNonce, phoneNonce)
        val n = (((h[0].toLong() and 0xff) shl 24) or ((h[1].toLong() and 0xff) shl 16) or
            ((h[2].toLong() and 0xff) shl 8) or (h[3].toLong() and 0xff)) % 1_000_000
        return "%03d %03d".format(n / 1000, n % 1000)
    }
}

/**
 * Рукопожатие Noise KK со стороны телефона. Ключ ноутбука известен заранее (привязка),
 * поэтому первое же сообщение доказывает, что пишет именно этот ноутбук.
 */
class NoiseResponder(
    private val myPrivate: ByteArray,
    private val myPublic: ByteArray,
    private val laptopPublic: ByteArray,
    private val ephemeralForTest: ByteArray? = null,
) {
    private var h = Secure.PROTOCOL.copyOf()
    private var ck = h.copyOf()
    private var k: ByteArray? = null
    private var n = 0L
    private var laptopEphemeral = ByteArray(0)
    private val cipher = Secure.newCipher()

    init {
        mixHash(Secure.PROLOGUE)
        // Заранее известные ключи: сначала начинающего (ноутбук), потом отвечающего.
        mixHash(laptopPublic)
        mixHash(myPublic)
    }

    private fun mixHash(data: ByteArray) {
        h = Secure.sha256(h, data)
    }

    private fun mixKey(input: ByteArray) {
        val (newCk, key) = Secure.hkdf(ck, input)
        ck = newCk
        k = key
        n = 0
    }

    private fun encryptAndHash(plain: ByteArray): ByteArray {
        val key = k ?: return plain.also { mixHash(it) }
        val out = Secure.aead(cipher, true, key, n++, h, plain)!!
        mixHash(out)
        return out
    }

    private fun decryptAndHash(data: ByteArray): ByteArray? {
        val key = k ?: return data.also { mixHash(it) }
        val out = Secure.aead(cipher, false, key, n++, h, data) ?: return null
        mixHash(data)
        return out
    }

    /** Первое сообщение ноутбука (e, es, ss): полезная нагрузка или null, если ключ не тот. */
    fun readFirst(message: ByteArray): ByteArray? {
        if (message.size < 32 + 16) return null
        laptopEphemeral = message.copyOfRange(0, 32)
        mixHash(laptopEphemeral)
        mixKey(X25519.computeSharedSecret(myPrivate, laptopEphemeral)) // es
        mixKey(X25519.computeSharedSecret(myPrivate, laptopPublic)) // ss
        return decryptAndHash(message.copyOfRange(32, message.size))
    }

    /** Ответ (e, ee, se) и ключи сеанса: первый - ноутбук → телефон, второй - телефон → ноутбук. */
    fun writeSecond(payload: ByteArray): Pair<ByteArray, Link> {
        val ePrivate = ephemeralForTest ?: X25519.generatePrivateKey()
        val ePublic = X25519.publicFromPrivate(ePrivate)
        mixHash(ePublic)
        mixKey(X25519.computeSharedSecret(ePrivate, laptopEphemeral)) // ee
        mixKey(X25519.computeSharedSecret(ePrivate, laptopPublic)) // se
        val body = encryptAndHash(payload)
        val (toPhone, toLaptop) = Secure.hkdf(ck, ByteArray(0))
        return (ePublic + body) to Link(sendKey = toLaptop, receiveKey = toPhone)
    }
}

/** Пакет после расшифровки. */
class Opened(val kind: Int, val flags: Int, val session: Int, val body: ByteArray)

/** Ключи сеанса: шифрование своих пакетов и проверка чужих. */
class Link(private val sendKey: ByteArray, private val receiveKey: ByteArray) {
    private var next = 0L
    private val sealer = Secure.newCipher()
    private val opener = Secure.newCipher()
    private val replay = Replay()

    /** Заголовок, номер u64, зашифрованное тело с меткой. Заголовок и номер защищены (AD). */
    @Synchronized
    fun seal(kind: Int, flags: Int, session: Int, body: ByteArray): ByteArray {
        val n = next++
        val ad = Wire.header(kind, session, flags).apply { putLong(n) }.array().copyOf(Wire.HEADER + 8)
        return ad + Secure.aead(sealer, true, sendKey, n, ad, body)!!
    }

    /** Только поток приёма. null - подделка, чужой ключ или повтор. */
    fun open(packet: ByteArray, length: Int): Opened? {
        if (length < Wire.HEADER + Secure.OVERHEAD) return null
        val ad = packet.copyOf(Wire.HEADER + 8)
        var n = 0L
        for (i in 7 downTo 0) n = (n shl 8) or (packet[Wire.HEADER + i].toLong() and 0xff)
        // Повтор отбрасываем до расшифровки; запоминаем номер только у подлинного пакета.
        if (!replay.fresh(n)) return null
        val body = Secure.aead(opener, false, receiveKey, n, ad, packet, Wire.HEADER + 8, length - Wire.HEADER - 8) ?: return null
        if (!replay.accept(n)) return null
        val session = (packet[4].toInt() and 0xff) or ((packet[5].toInt() and 0xff) shl 8) or
            ((packet[6].toInt() and 0xff) shl 16) or ((packet[7].toInt() and 0xff) shl 24)
        return Opened(packet[2].toInt() and 0xff, packet[3].toInt() and 0xff, session, body)
    }
}

/** Окно для отбрасывания повторов: принятые номера за последние 2048 пакетов. */
class Replay {
    private var max = 0L
    private var seenAny = false
    private val bits = LongArray(32)

    private fun has(n: Long): Boolean = bits[((n % W) / 64).toInt()] and (1L shl (n % 64).toInt()) != 0L
    private fun set(n: Long) { bits[((n % W) / 64).toInt()] = bits[((n % W) / 64).toInt()] or (1L shl (n % 64).toInt()) }
    private fun clear(n: Long) { bits[((n % W) / 64).toInt()] = bits[((n % W) / 64).toInt()] and (1L shl (n % 64).toInt()).inv() }

    /** Номер ещё не встречался и не слишком старый (ничего не запоминает). */
    fun fresh(n: Long): Boolean = n >= 0 && (!seenAny || n > max || (max - n < W && !has(n)))

    fun accept(n: Long): Boolean {
        if (n < 0) return false
        if (!seenAny || n > max) {
            if (!seenAny || n - max >= W) bits.fill(0) else for (m in max + 1 until n) clear(m)
            max = n
            seenAny = true
            set(n)
            return true
        }
        if (max - n >= W || has(n)) return false
        set(n)
        return true
    }

    private companion object {
        const val W = 2048L
    }
}

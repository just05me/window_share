package io.github.just05me.windowshare.net

import com.google.crypto.tink.subtle.X25519
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

/**
 * Совместимость с ноутбуком: те же постоянные ключи, что в `window-share noise-vector`
 * (desktop/src/crypto.rs, библиотека snow). Если вывод ноутбука изменится, обновить строки ниже.
 */
class NoiseTest {
    private fun key(start: Int) = ByteArray(32) { (start + it).toByte() }
    private fun hex(s: String) = Secure.unhex(s)!!

    private val laptopPub = hex("07a37cbc142093c8b755dc1b10e86cb426374ad16aa853ed0bdfc0b2b86d1c7c")
    private val phonePub = hex("64b101b1d0be5a8704bd078f9895001fc03e8e9f9522f188dd128d9846d48466")
    private val msg1 = hex("883186b800b41d5cf0429695da9b3cc4f328ebcd184a6e482fa578c103f06c77b5f441857c3e14b33ba9c0082b8a49c2ac78b61c3e")
    private val msg2 = hex("3a553d74792d727efa9b9a4cde3da1ad93f1a2d0c09cb639b1a3c0fda14cbe245d39d9a87727dec560628649f2028664")
    private val sealed = hex("57021001040302010000000000000000bc789bf98c37200064a827b63ce4c778afd5108a4b")

    @Test
    fun publicKeysMatchLaptop() {
        assertArrayEquals(laptopPub, X25519.publicFromPrivate(key(1)))
        assertArrayEquals(phonePub, X25519.publicFromPrivate(key(65)))
    }

    @Test
    fun handshakeMatchesLaptop() {
        val noise = NoiseResponder(key(65), phonePub, laptopPub, ephemeralForTest = key(193))
        assertArrayEquals(byteArrayOf(7, 0, 5, 0, 1), noise.readFirst(msg1))
        val (reply, link) = noise.writeSecond(ByteArray(0))
        assertArrayEquals(msg2, reply)
        // Пакет, зашифрованный ноутбуком ключами этого сеанса, открывается.
        val opened = link.open(sealed, sealed.size)
        assertNotNull(opened)
        assertEquals(0x10, opened!!.kind)
        assertEquals(1, opened.flags)
        assertEquals(0x01020304, opened.session)
        assertArrayEquals("hello".toByteArray(), opened.body)
        // Повтор отброшен.
        assertNull(link.open(sealed, sealed.size))
    }

    @Test
    fun strangerCannotStartSession() {
        val stranger = key(150)
        val noise = NoiseResponder(stranger, X25519.publicFromPrivate(stranger), laptopPub)
        assertNull(noise.readFirst(msg1))
    }

    @Test
    fun pairingCodeMatchesLaptopFormat() {
        val code = Secure.pairCode(ByteArray(32) { 1 }, ByteArray(32) { 2 }, ByteArray(16) { 3 }, ByteArray(16) { 4 })
        assertEquals("581 901", code)
        assertArrayEquals(
            hex("4ac216cbc07e5bc55cae1097eff510aee7c3653d6f73bd6cd1a691e4cd6c9763"),
            Secure.pairCommit(ByteArray(32) { 5 }, ByteArray(32) { 6 }, ByteArray(16) { 7 }),
        )
    }
}

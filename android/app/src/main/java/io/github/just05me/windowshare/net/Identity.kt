package io.github.just05me.windowshare.net

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import com.google.crypto.tink.subtle.X25519
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Ключ телефона X25519. Закрытый ключ лежит в файле приложения зашифрованным
 * ключом из Android Keystore: из копии файлов без самого телефона его не достать.
 */
class Identity private constructor(val private: ByteArray, val public: ByteArray) {
    val id: ByteArray get() = Secure.keyId(public)

    companion object {
        private const val ALIAS = "windowshare-identity"

        @Volatile private var cached: Identity? = null

        fun load(context: Context): Identity {
            cached?.let { return it }
            synchronized(this) {
                cached?.let { return it }
                val file = File(context.filesDir, "identity.bin")
                val private = file.takeIf { it.exists() }?.let { runCatching { unwrap(it.readBytes()) }.getOrNull() }
                    ?: X25519.generatePrivateKey().also { file.writeBytes(wrap(it)) }
                return Identity(private, X25519.publicFromPrivate(private)).also { cached = it }
            }
        }

        private fun keystoreKey(): SecretKey {
            val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
            (store.getKey(ALIAS, null) as? SecretKey)?.let { return it }
            val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
            generator.init(
                KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build(),
            )
            return generator.generateKey()
        }

        private fun wrap(data: ByteArray): ByteArray {
            val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, keystoreKey()) }
            return cipher.iv + cipher.doFinal(data)
        }

        private fun unwrap(blob: ByteArray): ByteArray {
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, keystoreKey(), GCMParameterSpec(128, blob, 0, 12))
            return cipher.doFinal(blob, 12, blob.size - 12)
        }
    }
}

/** Привязанный ноутбук. */
class Laptop(val public: ByteArray, val name: String) {
    val id: ByteArray get() = Secure.keyId(public)
}

/** Привязанные ноутбуки: строки «ключ<TAB>имя» в файле приложения. */
object Laptops {
    private fun file(context: Context) = File(context.filesDir, "laptops.txt")

    @Synchronized
    fun load(context: Context): List<Laptop> = runCatching {
        file(context).readLines().mapNotNull { line ->
            val parts = line.split('\t', limit = 2)
            val key = Secure.unhex(parts[0])?.takeIf { it.size == 32 } ?: return@mapNotNull null
            Laptop(key, parts.getOrElse(1) { "Ноутбук" })
        }
    }.getOrDefault(emptyList())

    @Synchronized
    private fun save(context: Context, laptops: List<Laptop>) {
        val tmp = File(context.filesDir, "laptops.new")
        tmp.writeText(laptops.joinToString("") { "${Secure.hex(it.public)}\t${it.name.replace('\n', ' ')}\n" })
        tmp.renameTo(file(context))
    }

    fun add(context: Context, laptop: Laptop) =
        save(context, load(context).filterNot { it.public.contentEquals(laptop.public) } + laptop)

    fun remove(context: Context, public: ByteArray) =
        save(context, load(context).filterNot { it.public.contentEquals(public) })

    fun find(context: Context, id: ByteArray): Laptop? = load(context).firstOrNull { it.id.contentEquals(id) }
}

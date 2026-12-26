package io.github.just05me.windowshare.net

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import android.provider.Settings
import android.util.Log

/**
 * Объявляет телефон в домашней сети (mDNS, служба `_windowshare._udp`), пока открыт экран
 * показа. Приложение на ноутбуке находит телефон само: адрес вписывать не нужно.
 * В записи - отпечаток ключа телефона (id) и версия протокола (v): по отпечатку ноутбук
 * узнаёт привязанный телефон и подключается к нему сам.
 */
class Advertiser(private val context: Context) {
    private val nsd = context.getSystemService(NsdManager::class.java)
    private var listener: NsdManager.RegistrationListener? = null

    /** Имя телефона, как его покажет ноутбук. */
    fun deviceName(): String =
        Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)?.takeIf { it.isNotBlank() }
            ?: Build.MODEL

    fun start(port: Int = Wire.PORT) {
        if (listener != null) return
        val info = NsdServiceInfo().apply {
            serviceName = deviceName()
            serviceType = Wire.SERVICE_TYPE
            this.port = port
            setAttribute("id", Secure.hex(Identity.load(context).id))
            setAttribute("v", Wire.VERSION.toString())
        }
        val l = object : NsdManager.RegistrationListener {
            override fun onServiceRegistered(info: NsdServiceInfo) {
                Log.i(TAG, "объявлен как ${info.serviceName}")
            }
            override fun onRegistrationFailed(info: NsdServiceInfo, error: Int) {
                Log.w(TAG, "не объявился: $error")
            }
            override fun onServiceUnregistered(info: NsdServiceInfo) {
                Log.i(TAG, "объявление снято")
            }
            override fun onUnregistrationFailed(info: NsdServiceInfo, error: Int) {
                Log.w(TAG, "не снялся: $error")
            }
        }
        listener = l
        nsd.registerService(info, NsdManager.PROTOCOL_DNS_SD, l)
    }

    fun stop() {
        val l = listener ?: return
        listener = null
        runCatching { nsd.unregisterService(l) }
    }

    private companion object {
        const val TAG = "WS-NSD"
    }
}

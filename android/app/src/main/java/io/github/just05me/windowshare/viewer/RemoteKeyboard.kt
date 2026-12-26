package io.github.just05me.windowshare.viewer

import android.content.Context
import android.text.InputType
import android.text.Selection
import android.util.Log
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

private const val TAG = "WS-KB"

/** Куда уходит набранное на клавиатуре телефона. */
interface KeySink {
    /** Знак текста (код Unicode). */
    fun text(codePoint: Int)

    /** Нажатие клавиши (keysym) вместе с выбранными модификаторами. */
    fun key(keysym: Int)

    /** Выбран Ctrl, Alt или Super: тогда буква - это сочетание, а не текст. */
    fun hasModifiers(): Boolean

    /** Сочетание с физической клавиатуры, подключённой к телефону: модификаторы заданы явно. */
    fun combo(keysym: Int, modifiers: List<Int>)
}

/**
 * Невидимое поле ввода: открывает клавиатуру телефона и пересылает набранное на ноутбук.
 *
 * Клавиатуры с подсказками сначала «сочиняют» слово (setComposingText), потом
 * подтверждают или заменяют его. Поэтому после каждого изменения сравниваем буфер с тем,
 * что уже ушло, и отправляем только разницу: лишнее стираем Backspace, новое допечатываем.
 * Курсор в буфере всегда в конце: движение курсора (жест по пробелу) уходит стрелками.
 */
class RemoteInputView(context: Context, private val sink: KeySink) : View(context) {
    init {
        isFocusable = true
        isFocusableInTouchMode = true
    }

    private val imm get() = context.getSystemService(InputMethodManager::class.java)

    override fun onCheckIsTextEditor() = true

    /** Клавиши мимо экранной клавиатуры: физическая клавиатура телефона и `adb shell input`. */
    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (keyCode == KeyEvent.KEYCODE_BACK) return super.onKeyDown(keyCode, event)
        val modifiers = buildList {
            if (event.isCtrlPressed) add(Keysym.CONTROL)
            if (event.isAltPressed) add(Keysym.ALT)
            if (event.isMetaPressed) add(Keysym.SUPER)
        }
        val special = Keysym.fromKeyCode(keyCode)
        val unicode = event.getUnicodeChar(event.metaState and KeyEvent.META_SHIFT_MASK)
        when {
            special != 0 && modifiers.isEmpty() -> sink.key(special)
            special != 0 -> sink.combo(special, modifiers)
            unicode != 0 && modifiers.isNotEmpty() -> sink.combo(Keysym.forShortcut(unicode), modifiers)
            unicode != 0 -> sink.text(unicode)
            else -> return super.onKeyDown(keyCode, event)
        }
        return true
    }

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
        Log.d(TAG, "клавиатура подключилась к полю ввода")
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or
            InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
            InputType.TYPE_TEXT_FLAG_MULTI_LINE
        // Без полноэкранного поля в горизонтальном положении, без кнопки «Готово»
        // и без запоминания набранного клавиатурой (это может быть пароль ноутбука).
        outAttrs.imeOptions = EditorInfo.IME_ACTION_NONE or
            EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_FULLSCREEN or
            EditorInfo.IME_FLAG_NO_ENTER_ACTION or
            EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        outAttrs.initialSelStart = 0
        outAttrs.initialSelEnd = 0
        return Connection()
    }

    fun show() {
        val focused = requestFocus()
        Log.d(TAG, "показать клавиатуру: фокус ${if (focused) "есть" else "НЕТ"}")
        // После смены фокуса клавиатура подключается не сразу: показываем на следующем кадре.
        post {
            imm.showSoftInput(this, 0)
            ViewCompat.getWindowInsetsController(this)?.show(WindowInsetsCompat.Type.ime())
        }
    }

    fun hide() {
        imm.hideSoftInputFromWindow(windowToken, 0)
        clearFocus()
    }

    /**
     * Забыть набранное: клавиши с панели (стрелки, Esc) сдвинули курсор на ноутбуке,
     * и сочиняемое клавиатурой слово больше не стоит перед ним.
     */
    fun forget() {
        if (hasFocus()) imm.restartInput(this)
    }

    private inner class Connection : BaseInputConnection(this@RemoteInputView, true) {
        /** Что из буфера уже ушло на ноутбук. */
        private var sent = ""

        private fun sync() {
            val e = editable ?: return
            val now = e.toString()
            Log.d(TAG, "буфер «$now», отправлено «$sent»")
            if (now != sent) {
                if (sink.hasModifiers()) {
                    // С Ctrl или Alt буква - это сочетание: Ctrl+C, а не «c».
                    val added = if (now.length > sent.length && now.startsWith(sent)) now.substring(sent.length) else ""
                    added.codePoints().forEach { sink.key(Keysym.forShortcut(it)) }
                    shortcutDone()
                    return
                }
                var p = 0
                val max = minOf(now.length, sent.length)
                while (p < max && now[p] == sent[p]) p++
                // Не разрезать пару суррогатов (эмодзи) пополам.
                if (p > 0 && Character.isHighSurrogate(now[p - 1])) p--
                repeat(sent.codePointCount(p, sent.length)) { sink.key(Keysym.BACKSPACE) }
                now.substring(p).codePoints().forEach { cp ->
                    if (cp == '\n'.code) sink.key(Keysym.RETURN) else sink.text(cp)
                }
                sent = now
            }
            // После Enter и на длинном тексте буфер больше не нужен.
            val composing = getComposingSpanStart(e) >= 0
            if (now.endsWith("\n") || (!composing && now.length > 200)) reset() else report()
        }

        private fun reset() {
            editable?.clear()
            sent = ""
            report()
        }

        /** После сочетания клавиатура телефона должна забыть сочиняемое слово, иначе допечатает его. */
        private fun shortcutDone() {
            reset()
            post { imm.restartInput(this@RemoteInputView) }
        }

        /** Сообщить клавиатуре, где курсор и сочиняемое слово. */
        private fun report() {
            val e = editable ?: return
            imm.updateSelection(
                this@RemoteInputView,
                Selection.getSelectionStart(e), Selection.getSelectionEnd(e),
                getComposingSpanStart(e), getComposingSpanEnd(e),
            )
        }

        /** Убрать из буфера последний знак, уже стёртый на ноутбуке. */
        private fun dropLast() {
            val e = editable ?: return
            if (e.isEmpty()) return
            val start = e.toString().offsetByCodePoints(e.length, -1)
            e.delete(start, e.length)
            sent = e.toString()
            report()
        }

        override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
            val r = super.commitText(text, newCursorPosition)
            sync()
            return r
        }

        override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
            val r = super.setComposingText(text, newCursorPosition)
            sync()
            return r
        }

        override fun finishComposingText(): Boolean {
            val r = super.finishComposingText()
            sync()
            return r
        }

        override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
            val have = editable?.length ?: 0
            // Стирают больше, чем есть в буфере: это текст, набранный раньше (буфер уже очищен).
            repeat((beforeLength - have).coerceAtLeast(0)) { sink.key(Keysym.BACKSPACE) }
            val r = super.deleteSurroundingText(minOf(beforeLength, have), 0)
            repeat(afterLength.coerceAtLeast(0)) { sink.key(Keysym.DELETE) }
            sync()
            return r
        }

        override fun sendKeyEvent(event: KeyEvent): Boolean {
            if (event.action != KeyEvent.ACTION_DOWN) return true
            Log.d(TAG, "клавиша ${KeyEvent.keyCodeToString(event.keyCode)}")
            val keysym = Keysym.fromKeyCode(event.keyCode)
            val unicode = event.unicodeChar
            val modifiers = sink.hasModifiers()
            when {
                keysym == Keysym.BACKSPACE && !modifiers -> {
                    sink.key(Keysym.BACKSPACE)
                    dropLast()
                }
                keysym != 0 -> {
                    // Стрелки, Enter, сочетания: курсор на ноутбуке ушёл, буфер больше не верен.
                    sink.key(keysym)
                    reset()
                }
                unicode != 0 && modifiers -> {
                    sink.key(Keysym.forShortcut(unicode))
                    shortcutDone()
                }
                unicode != 0 -> sink.text(unicode)
            }
            return true
        }

        override fun setSelection(start: Int, end: Int): Boolean {
            val cursor = editable?.length ?: 0
            val delta = start - cursor
            repeat(kotlin.math.abs(delta)) { sink.key(if (delta < 0) Keysym.LEFT else Keysym.RIGHT) }
            // Курсор на ноутбуке ушёл: текст буфера больше не стоит перед ним.
            if (delta != 0) reset()
            return true
        }

        override fun performEditorAction(actionCode: Int): Boolean {
            sink.key(Keysym.RETURN)
            return true
        }
    }
}

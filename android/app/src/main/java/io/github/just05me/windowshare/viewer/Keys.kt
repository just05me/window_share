package io.github.just05me.windowshare.viewer

import android.view.KeyEvent

/** keysym X11 клавиш, которые телефон шлёт ноутбуку. */
object Keysym {
    const val BACKSPACE = 0xff08
    const val TAB = 0xff09
    const val RETURN = 0xff0d
    const val ESCAPE = 0xff1b
    const val HOME = 0xff50
    const val LEFT = 0xff51
    const val UP = 0xff52
    const val RIGHT = 0xff53
    const val DOWN = 0xff54
    const val PAGE_UP = 0xff55
    const val PAGE_DOWN = 0xff56
    const val END = 0xff57
    const val INSERT = 0xff63
    const val F1 = 0xffbe
    const val SHIFT = 0xffe1
    const val CONTROL = 0xffe3
    const val ALT = 0xffe9
    const val SUPER = 0xffeb
    const val DELETE = 0xffff

    /** Служебная клавиша Android → keysym; 0 - клавиша не служебная. */
    fun fromKeyCode(code: Int): Int = when (code) {
        KeyEvent.KEYCODE_DEL -> BACKSPACE
        KeyEvent.KEYCODE_FORWARD_DEL -> DELETE
        KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> RETURN
        KeyEvent.KEYCODE_TAB -> TAB
        KeyEvent.KEYCODE_ESCAPE -> ESCAPE
        KeyEvent.KEYCODE_DPAD_LEFT -> LEFT
        KeyEvent.KEYCODE_DPAD_RIGHT -> RIGHT
        KeyEvent.KEYCODE_DPAD_UP -> UP
        KeyEvent.KEYCODE_DPAD_DOWN -> DOWN
        KeyEvent.KEYCODE_MOVE_HOME -> HOME
        KeyEvent.KEYCODE_MOVE_END -> END
        KeyEvent.KEYCODE_PAGE_UP -> PAGE_UP
        KeyEvent.KEYCODE_PAGE_DOWN -> PAGE_DOWN
        KeyEvent.KEYCODE_INSERT -> INSERT
        in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> F1 + (code - KeyEvent.KEYCODE_F1)
        else -> 0
    }

    private const val CYRILLIC = "йцукенгшщзхъфывапролджэячсмитьбюё"
    private const val LATIN = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`"

    /**
     * Клавиша сочетания для знака. Кириллица - та же клавиша латинской раскладки:
     * Ctrl+С в русской раскладке - это Ctrl+C.
     */
    fun forShortcut(codePoint: Int): Int {
        val lower = Character.toLowerCase(codePoint)
        val i = CYRILLIC.indexOf(lower.toChar())
        if (i >= 0) return LATIN[i].code
        return if (lower < 0x100) lower else 0x01000000 or lower
    }
}

package com.carriez.flutter_hbb

import android.view.KeyEvent
import android.view.MotionEvent
import kotlin.math.max
import kotlin.math.min

const val RIGHT_DOWN = 17

/**
 * Turns RustDesk mouse and touch messages into real touchscreen events.
 *
 * The button meanings match [InputService]: right click is a long press, the middle button is Home
 * (Recents when held) and the side button is Back.
 */
class PointerGestures(
    private val sink: Sink,
    private val longPressMs: Long,
    private val screenSize: () -> Pair<Int, Int>,
) {
    interface Sink {
        fun touch(action: Int, xs: FloatArray, ys: FloatArray)
        fun scroll(x: Float, y: Float, horizontal: Float, vertical: Float)
        fun pressKey(keyCode: Int)
        /** Runs [task] later on the thread that calls into this class. */
        fun postDelayed(delayMs: Long, task: () -> Unit)
    }

    private var x = 0f
    private var y = 0f
    private var fingerDown = false
    private var middleDown = false
    private var pinchRadius = 0f // 0 = no pinch in progress
    private var pressId = 0

    fun mouse(mask: Int, px: Int, py: Int) {
        if (mask == MOUSE_TYPE_WHEEL) {
            // px, py are scroll steps here, not a position.
            sink.scroll(x, y, sign(px), sign(py))
            return
        }
        // Buttons act where the last move went; the position they carry themselves is always 0,0.
        when (mask) {
            0, LEFT_MOVE -> {
                moveTo(px, py)
                if (fingerDown) single(MotionEvent.ACTION_MOVE)
            }
            LEFT_DOWN -> down()
            LEFT_UP -> up()
            RIGHT_UP -> longPress()
            WHEEL_BUTTON_DOWN -> {
                middleDown = true
                val id = ++pressId
                sink.postDelayed(LONG_TAP_DELAY) {
                    if (middleDown && id == pressId) {
                        middleDown = false
                        sink.pressKey(KeyEvent.KEYCODE_APP_SWITCH)
                    }
                }
            }
            WHEEL_BUTTON_UP -> if (middleDown) {
                middleDown = false
                sink.pressKey(KeyEvent.KEYCODE_HOME)
            }
            BACK_UP -> sink.pressKey(KeyEvent.KEYCODE_BACK)
        }
    }

    fun touch(mask: Int, px: Int, py: Int) {
        when (mask) {
            TOUCH_PAN_START -> {
                moveTo(px, py)
                down()
            }
            TOUCH_PAN_UPDATE -> {
                moveTo((x - px).toInt(), (y - py).toInt())
                if (fingerDown) single(MotionEvent.ACTION_MOVE)
            }
            TOUCH_PAN_END -> up()
            TOUCH_SCALE -> pinch(px)
        }
    }

    private fun longPress() {
        if (fingerDown) return
        down()
        val id = pressId
        sink.postDelayed(longPressMs) {
            if (id == pressId) up()
        }
    }

    // delta is the change of the scale factor times 1000, and 0 ends the gesture.
    private fun pinch(delta: Int) {
        if (delta == 0) {
            endPinch()
            return
        }
        val (width, height) = screenSize()
        val limit = min(width, height) / 2f - 1
        if (limit <= PINCH_MIN_RADIUS) return
        if (pinchRadius == 0f) {
            up()
            pinchRadius = limit / 2
            val (xs, ys) = pinchPoints(width, height)
            sink.touch(MotionEvent.ACTION_DOWN, floatArrayOf(xs[0]), floatArrayOf(ys[0]))
            sink.touch(SECOND_FINGER_DOWN, xs, ys)
        }
        pinchRadius = (pinchRadius * (1 + delta / 1000f)).coerceIn(PINCH_MIN_RADIUS, limit)
        val (xs, ys) = pinchPoints(width, height)
        sink.touch(MotionEvent.ACTION_MOVE, xs, ys)
    }

    private fun endPinch() {
        if (pinchRadius == 0f) return
        val (width, height) = screenSize()
        val (xs, ys) = pinchPoints(width, height)
        sink.touch(SECOND_FINGER_UP, xs, ys)
        sink.touch(MotionEvent.ACTION_UP, floatArrayOf(xs[0]), floatArrayOf(ys[0]))
        pinchRadius = 0f
    }

    // Two fingers on a horizontal line around the pointer, shifted so that both stay on screen.
    private fun pinchPoints(width: Int, height: Int): Pair<FloatArray, FloatArray> {
        val cx = x.coerceIn(pinchRadius, width - 1 - pinchRadius)
        val cy = y.coerceIn(0f, height - 1f)
        return Pair(floatArrayOf(cx - pinchRadius, cx + pinchRadius), floatArrayOf(cy, cy))
    }

    private fun down() {
        endPinch()
        if (fingerDown) up()
        pressId++
        fingerDown = true
        single(MotionEvent.ACTION_DOWN)
    }

    private fun up() {
        if (!fingerDown) return
        fingerDown = false
        single(MotionEvent.ACTION_UP)
    }

    private fun single(action: Int) = sink.touch(action, floatArrayOf(x), floatArrayOf(y))

    private fun moveTo(px: Int, py: Int) {
        x = max(0, px).toFloat()
        y = max(0, py).toFloat()
    }

    private fun sign(v: Int) = v.compareTo(0).toFloat()

    companion object {
        private const val PINCH_MIN_RADIUS = 30f
        private const val SECOND_FINGER_DOWN =
            MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
        private const val SECOND_FINGER_UP =
            MotionEvent.ACTION_POINTER_UP or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
    }
}

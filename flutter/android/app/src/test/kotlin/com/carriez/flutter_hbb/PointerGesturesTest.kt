package com.carriez.flutter_hbb

import android.view.KeyEvent
import android.view.MotionEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class PointerGesturesTest {
    private val log = mutableListOf<String>()
    private val delayed = mutableListOf<Pair<Long, () -> Unit>>()
    private val sink = object : PointerGestures.Sink {
        override fun touch(action: Int, xs: FloatArray, ys: FloatArray) {
            log += "$action " + xs.indices.joinToString(" ") { "${xs[it].toInt()},${ys[it].toInt()}" }
        }

        override fun scroll(x: Float, y: Float, horizontal: Float, vertical: Float) {
            log += "scroll ${x.toInt()},${y.toInt()} $horizontal,$vertical"
        }

        override fun pressKey(keyCode: Int) {
            log += "key $keyCode"
        }

        override fun postDelayed(delayMs: Long, task: () -> Unit) {
            delayed += Pair(delayMs, task)
        }
    }
    private val gestures = PointerGestures(sink, 500) { Pair(1080, 2400) }

    private fun runDelayed() = delayed.toList().also { delayed.clear() }.forEach { it.second() }

    @Test
    fun dragIsOneContinuousTouch() {
        gestures.mouse(0, 10, 20)
        gestures.mouse(LEFT_DOWN, 0, 0)
        gestures.mouse(LEFT_MOVE, 30, 40)
        gestures.mouse(0, 50, 60)
        gestures.mouse(LEFT_UP, 0, 0)
        gestures.mouse(0, 70, 80)
        assertEquals(listOf("0 10,20", "2 30,40", "2 50,60", "1 50,60"), log)
    }

    @Test
    fun rightClickHoldsForLongPress() {
        gestures.mouse(0, 5, 5)
        gestures.mouse(RIGHT_DOWN, 0, 0)
        gestures.mouse(RIGHT_UP, 0, 0)
        assertEquals(listOf("0 5,5"), log)
        assertEquals(500L, delayed.single().first)
        runDelayed()
        assertEquals(listOf("0 5,5", "1 5,5"), log)
    }

    @Test
    fun longPressTimerDoesNotReleaseANewTouch() {
        gestures.mouse(RIGHT_UP, 0, 0)
        gestures.mouse(LEFT_DOWN, 0, 0)
        log.clear()
        runDelayed()
        assertTrue(log.isEmpty())
    }

    @Test
    fun middleButtonIsHomeOrRecents() {
        gestures.mouse(WHEEL_BUTTON_DOWN, 0, 0)
        gestures.mouse(WHEEL_BUTTON_UP, 0, 0)
        runDelayed()
        assertEquals(listOf("key ${KeyEvent.KEYCODE_HOME}"), log)
        log.clear()
        gestures.mouse(WHEEL_BUTTON_DOWN, 0, 0)
        runDelayed()
        gestures.mouse(WHEEL_BUTTON_UP, 0, 0)
        assertEquals(listOf("key ${KeyEvent.KEYCODE_APP_SWITCH}"), log)
    }

    @Test
    fun wheelScrollsAtThePointer() {
        gestures.mouse(0, 100, 200)
        gestures.mouse(MOUSE_TYPE_WHEEL, 0, -3)
        assertEquals(listOf("scroll 100,200 0.0,-1.0"), log)
    }

    @Test
    fun panUpdatesAreRelative() {
        gestures.touch(TOUCH_PAN_START, 100, 100)
        gestures.touch(TOUCH_PAN_UPDATE, 10, -20)
        gestures.touch(TOUCH_PAN_END, 0, 0)
        assertEquals(listOf("0 100,100", "2 90,120", "1 90,120"), log)
    }

    @Test
    fun pinchUsesTwoFingersAndStaysOnScreen() {
        gestures.mouse(0, 0, 1200)
        repeat(50) { gestures.touch(TOUCH_SCALE, 200, 0) }
        gestures.touch(TOUCH_SCALE, 0, 0)
        val secondDown = MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
        val secondUp = MotionEvent.ACTION_POINTER_UP or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT)
        assertTrue(log[0].startsWith("${MotionEvent.ACTION_DOWN} "))
        assertTrue(log[1].startsWith("$secondDown "))
        assertTrue(log[log.size - 2].startsWith("$secondUp "))
        assertTrue(log.last().startsWith("${MotionEvent.ACTION_UP} "))
        val xs = log.flatMap { line -> line.split(" ").drop(1).map { it.split(",")[0].toInt() } }
        assertTrue(xs.all { it in 0 until 1080 })
    }
}

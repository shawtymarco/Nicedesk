package com.carriez.flutter_hbb

import android.os.SystemClock
import android.util.Log
import android.view.InputDevice
import android.view.InputEvent
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.MotionEvent.PointerCoords
import android.view.MotionEvent.PointerProperties
import androidx.annotation.Keep
import java.lang.reflect.Method
import kotlin.system.exitProcess

/** Runs in a process Shizuku starts as the shell user, which may inject real input events. */
@Keep
class ShellInputService : IShellInput.Stub() {
    private val injector: Pair<Any, Method>? = findInjector()
    private var touchDownTime = 0L
    private var keyDownTime = 0L

    override fun destroy() {
        exitProcess(0)
    }

    override fun touch(action: Int, xs: FloatArray, ys: FloatArray) {
        val now = SystemClock.uptimeMillis()
        if (action == MotionEvent.ACTION_DOWN) {
            touchDownTime = now
        }
        inject(
            motion(
                touchDownTime, now, action, xs, ys,
                MotionEvent.TOOL_TYPE_FINGER, InputDevice.SOURCE_TOUCHSCREEN
            )
        )
    }

    override fun scroll(x: Float, y: Float, horizontal: Float, vertical: Float) {
        val now = SystemClock.uptimeMillis()
        inject(
            motion(
                now, now, MotionEvent.ACTION_SCROLL, floatArrayOf(x), floatArrayOf(y),
                MotionEvent.TOOL_TYPE_MOUSE, InputDevice.SOURCE_MOUSE
            ) {
                it.setAxisValue(MotionEvent.AXIS_HSCROLL, horizontal)
                it.setAxisValue(MotionEvent.AXIS_VSCROLL, vertical)
            }
        )
    }

    override fun key(action: Int, keyCode: Int, metaState: Int) {
        val now = SystemClock.uptimeMillis()
        if (action == KeyEvent.ACTION_DOWN) {
            keyDownTime = now
        }
        inject(
            KeyEvent(
                keyDownTime, now, action, keyCode, 0, metaState,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD
            )
        )
    }

    override fun allowScreenCapture(packageName: String): Boolean {
        return try {
            ProcessBuilder("appops", "set", packageName, "PROJECT_MEDIA", "allow")
                .redirectErrorStream(true).start().waitFor() == 0
        } catch (e: Exception) {
            Log.e(TAG, "appops failed", e)
            false
        }
    }

    private fun motion(
        downTime: Long,
        eventTime: Long,
        action: Int,
        xs: FloatArray,
        ys: FloatArray,
        tool: Int,
        source: Int,
        extra: (PointerCoords) -> Unit = {},
    ): MotionEvent {
        val properties = Array(xs.size) { i ->
            PointerProperties().apply {
                id = i
                toolType = tool
            }
        }
        val coords = Array(xs.size) { i ->
            PointerCoords().apply {
                x = xs[i]
                y = ys[i]
                pressure = 1f
                size = 1f
                extra(this)
            }
        }
        return MotionEvent.obtain(
            downTime, eventTime, action, xs.size, properties, coords,
            0, 0, 1f, 1f, 0, 0, source, 0
        )
    }

    private fun inject(event: InputEvent) {
        val (target, method) = injector ?: return
        try {
            method.invoke(target, event, INJECT_INPUT_EVENT_MODE_ASYNC)
        } catch (e: Exception) {
            Log.e(TAG, "inject failed", e)
        } finally {
            (event as? MotionEvent)?.recycle()
        }
    }

    private fun findInjector(): Pair<Any, Method>? {
        // InputManagerGlobal took over in Android 14.
        for (name in arrayOf(
            "android.hardware.input.InputManagerGlobal",
            "android.hardware.input.InputManager"
        )) {
            try {
                val type = Class.forName(name)
                val instance = type.getDeclaredMethod("getInstance").invoke(null) ?: continue
                val method = type.getMethod(
                    "injectInputEvent", InputEvent::class.java, Int::class.javaPrimitiveType
                )
                return Pair(instance, method)
            } catch (e: ReflectiveOperationException) {
                Log.w(TAG, "$name not usable: $e")
            }
        }
        Log.e(TAG, "no way to inject input")
        return null
    }

    companion object {
        private const val TAG = "ShellInputService"
        private const val INJECT_INPUT_EVENT_MODE_ASYNC = 0
    }
}

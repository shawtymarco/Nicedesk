package com.carriez.flutter_hbb

import android.content.ComponentName
import android.content.Context
import android.content.ServiceConnection
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.RemoteException
import android.util.Log
import android.view.KeyEvent
import android.view.ViewConfiguration
import hbb.KeyEventConverter
import hbb.MessageOuterClass
import hbb.MessageOuterClass.ControlKey
import hbb.MessageOuterClass.KeyboardMode
import rikka.shizuku.Shizuku

/**
 * Input through Shizuku. It is used whenever Shizuku runs and the user allowed it; otherwise
 * [InputService] keeps handling everything with accessibility gestures.
 */
object ShellInput {
    private const val TAG = "ShellInput"
    private const val PERMISSION_REQUEST = 7001
    private val SHORTCUT_MODIFIERS = setOf(
        ControlKey.Control, ControlKey.RControl, ControlKey.Alt, ControlKey.RAlt, ControlKey.Meta
    )

    private const val KEY_DISABLED = "KEY_SHELL_INPUT_DISABLED"

    private var started = false
    private lateinit var prefs: SharedPreferences
    private lateinit var packageName: String
    private lateinit var onChanged: () -> Unit

    @Volatile
    private var service: IShellInput? = null

    // One thread, so that delayed events keep their order with the ones from the network.
    private val handler by lazy { Handler(HandlerThread("ShellInput").apply { start() }.looper) }

    val isReady: Boolean
        get() = service != null

    private val sink = object : PointerGestures.Sink {
        override fun touch(action: Int, xs: FloatArray, ys: FloatArray) =
            call { it.touch(action, xs, ys) }

        override fun scroll(x: Float, y: Float, horizontal: Float, vertical: Float) =
            call { it.scroll(x, y, horizontal, vertical) }

        override fun pressKey(keyCode: Int) = call {
            it.key(KeyEvent.ACTION_DOWN, keyCode, 0)
            it.key(KeyEvent.ACTION_UP, keyCode, 0)
        }

        override fun postDelayed(delayMs: Long, task: () -> Unit) {
            handler.postDelayed(task, delayMs)
        }
    }

    private val gestures = PointerGestures(
        sink,
        ViewConfiguration.getLongPressTimeout() + ViewConfiguration.getTapTimeout().toLong()
    ) { Pair(SCREEN_INFO.width * SCREEN_INFO.scale, SCREEN_INFO.height * SCREEN_INFO.scale) }

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName?, binder: IBinder?) {
            if (binder == null || !binder.pingBinder()) return
            val shell = IShellInput.Stub.asInterface(binder)
            service = shell
            handler.post {
                call { Log.i(TAG, "screen capture allowed: ${it.allowScreenCapture(packageName)}") }
            }
            onChanged()
        }

        override fun onServiceDisconnected(name: ComponentName?) {
            service = null
            onChanged()
        }
    }

    @Synchronized
    fun start(context: Context, onChanged: () -> Unit) {
        this.onChanged = onChanged
        if (started) return
        prefs = context.applicationContext
            .getSharedPreferences(KEY_SHARED_PREFERENCES, Context.MODE_PRIVATE)
        if (prefs.getBoolean(KEY_DISABLED, false)) return
        started = true
        packageName = context.packageName
        Shizuku.addRequestPermissionResultListener { code, result ->
            if (code == PERMISSION_REQUEST && result == PackageManager.PERMISSION_GRANTED) bind()
        }
        Shizuku.addBinderDeadListener {
            service = null
            onChanged()
        }
        // Also fires right away if Shizuku is already running.
        Shizuku.addBinderReceivedListenerSticky { connect() }
    }

    private fun connect() {
        if (isReady || prefs.getBoolean(KEY_DISABLED, false) || !Shizuku.pingBinder()) return
        when {
            Shizuku.isPreV11() -> Log.w(TAG, "Shizuku is too old")
            Shizuku.checkSelfPermission() == PackageManager.PERMISSION_GRANTED -> bind()
            !Shizuku.shouldShowRequestPermissionRationale() ->
                Shizuku.requestPermission(PERMISSION_REQUEST)
        }
    }

    /** The user switched input control off; stays off until [enable]. */
    @Synchronized
    fun stop() {
        if (!::prefs.isInitialized) return
        prefs.edit().putBoolean(KEY_DISABLED, true).apply()
        if (isReady) {
            Shizuku.unbindUserService(userServiceArgs(), connection, true)
        }
        service = null
        onChanged()
    }

    @Synchronized
    fun enable(context: Context) {
        if (!::prefs.isInitialized) return
        prefs.edit().putBoolean(KEY_DISABLED, false).apply()
        if (started) connect() else start(context, onChanged)
    }

    fun pointer(kind: Int, mask: Int, x: Int, y: Int) {
        val scale = SCREEN_INFO.scale
        handler.post {
            when {
                kind == 0 && mask == TOUCH_SCALE -> gestures.touch(mask, x, y)
                kind == 0 -> gestures.touch(mask, x * scale, y * scale)
                mask == MOUSE_TYPE_WHEEL -> gestures.mouse(mask, x, y)
                else -> gestures.mouse(mask, x * scale, y * scale)
            }
        }
    }

    /** Returns false if the event is text, which [InputService] can commit as is. */
    fun key(data: ByteArray): Boolean {
        val event = MessageOuterClass.KeyEvent.parseFrom(data)
        if (event.hasSeq()) return false
        val plainText = event.hasChr() && event.mode == KeyboardMode.Legacy &&
            event.modifiersList.none { it in SHORTCUT_MODIFIERS }
        if (plainText && InputService.isOpen) return false
        val converted = KeyEventConverter.toAndroidKeyEvent(event)
        if (converted.keyCode == KeyEvent.KEYCODE_UNKNOWN) return false
        handler.post {
            call {
                it.key(converted.action, converted.keyCode, converted.metaState)
                if (event.press) {
                    it.key(KeyEvent.ACTION_UP, converted.keyCode, converted.metaState)
                }
            }
        }
        return true
    }

    private fun bind() = Shizuku.bindUserService(userServiceArgs(), connection)

    private fun userServiceArgs() =
        Shizuku.UserServiceArgs(ComponentName(packageName, ShellInputService::class.java.name))
            .daemon(false)
            .processNameSuffix("shell_input")
            .version(BuildConfig.VERSION_CODE)

    private fun call(block: (IShellInput) -> Unit) {
        val shell = service ?: return
        try {
            block(shell)
        } catch (e: RemoteException) {
            Log.w(TAG, "shell service is gone", e)
            service = null
            onChanged()
        }
    }
}

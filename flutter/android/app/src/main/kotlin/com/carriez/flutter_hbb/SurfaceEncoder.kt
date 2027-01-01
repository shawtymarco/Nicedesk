package com.carriez.flutter_hbb

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import android.util.Log
import android.view.Surface
import ffi.FFI
import java.util.concurrent.FutureTask

/**
 * Encodes what is drawn into [input] and hands every packet straight to Rust.
 *
 * A picture only gets encoded when the encoder and the network are ready for it, and then it is
 * the newest one.
 */
class SurfaceEncoder private constructor(
    private val session: Int,
    private val codec: MediaCodec,
    private val thread: HandlerThread,
) {
    private val handler = Handler(thread.looper)

    // Only used on [thread].
    private var encoderInput: Surface? = null
    private var picture: LatestPicture? = null
    private var paused = false
    private val inEncoder = ArrayDeque<Long>()
    private val tryToGoOn = object : Runnable {
        override fun run() {
            if (FFI.maySurfaceEncoderGoOn(session)) goOn() else handler.postDelayed(this, GO_ON_AFTER_MS)
        }
    }

    val input: Surface
        get() = onThread { picture!!.input }

    private val callback = object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {}
        override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {}

        override fun onOutputBufferAvailable(
            codec: MediaCodec,
            index: Int,
            info: MediaCodec.BufferInfo
        ) {
            val actions = try {
                val buffer = codec.getOutputBuffer(index)
                val actions = if (buffer == null || info.size <= 0) 0 else FFI.onSurfaceEncoderFrame(
                    session, buffer, info.offset, info.size, info.flags, info.presentationTimeUs
                )
                codec.releaseOutputBuffer(index, false)
                actions
            } catch (e: IllegalStateException) {
                // The codec failed, and onError follows.
                Log.w(TAG, "output dropped", e)
                return
            }
            if (actions and MAKE_KEY_FRAME != 0) {
                requestKeyFrame()
            }
            if (actions and PAUSE != 0) {
                paused = true
                handler.removeCallbacks(tryToGoOn)
                handler.postDelayed(tryToGoOn, GO_ON_AFTER_MS)
            }
            if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG == 0) {
                while (inEncoder.isNotEmpty() && inEncoder.first() <= info.presentationTimeUs) {
                    inEncoder.removeFirst()
                }
                encodeIfReady()
            }
        }

        override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) = fail("codec: $e")
    }

    private fun fail(reason: String) {
        Log.e(TAG, reason)
        FFI.onSurfaceEncoderError(session)
    }

    private fun encodeIfReady() {
        val picture = picture ?: return
        if (picture.isNew && !paused && inEncoder.size < MAX_IN_ENCODER) {
            inEncoder.addLast(picture.copyToOutput())
        }
    }

    /** Goes on after [FFI.onSurfaceEncoderFrame] asked for a pause. */
    fun resume() {
        handler.post(::goOn)
    }

    private fun goOn() {
        paused = false
        handler.removeCallbacks(tryToGoOn)
        encodeIfReady()
    }

    fun requestKeyFrame() {
        setParameter(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
    }

    fun setBitrate(kbps: Int) {
        setParameter(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, kbps * 1000)
    }

    private fun setParameter(key: String, value: Int) {
        try {
            codec.setParameters(Bundle().apply { putInt(key, value) })
        } catch (e: IllegalStateException) {
            Log.w(TAG, "set $key failed", e)
        }
    }

    private fun start(mime: String, format: MediaFormat, width: Int, height: Int) = onThread {
        codec.setCallback(callback, handler)
        codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        val surface = codec.createInputSurface()
        encoderInput = surface
        picture = LatestPicture(surface, width, height, handler, ::encodeIfReady, ::fail)
        codec.start()
        Log.i(TAG, "$mime ${width}x$height, ${format.getInteger(MediaFormat.KEY_FRAME_RATE)} fps")
    }

    fun release() {
        onThread {
            handler.removeCallbacksAndMessages(null)
            picture?.release()
            picture = null
            try {
                codec.stop()
            } catch (e: IllegalStateException) {
                Log.w(TAG, "stop failed", e)
            }
            codec.release()
            encoderInput?.release()
        }
        thread.quitSafely()
    }

    private fun <T> onThread(block: () -> T): T {
        val task = FutureTask(block)
        handler.post(task)
        return task.get()
    }

    companion object {
        private const val TAG = "SurfaceEncoder"
        private const val DEFAULT_FPS = 60
        private const val KEY_FRAME_INTERVAL_S = 10
        private const val GO_ON_AFTER_MS = 30L
        // More would only wait inside an encoder that is slower than the screen.
        private const val MAX_IN_ENCODER = 2

        // Same as ENCODER_* in libs/scrap/src/android/ffi.rs.
        private const val MAKE_KEY_FRAME = 1
        private const val PAUSE = 2

        // Pushes the last frame out of encoders that hold one back, and sharpens a still screen.
        private const val REPEAT_AFTER_US = 100_000L

        fun create(
            session: Int,
            codecName: String,
            h264: Boolean,
            width: Int,
            height: Int,
            kbps: Int,
            screenFps: Int
        ): SurfaceEncoder? {
            val mime = if (h264) MediaFormat.MIMETYPE_VIDEO_AVC else MediaFormat.MIMETYPE_VIDEO_HEVC
            var encoder: SurfaceEncoder? = null
            return try {
                val codec = MediaCodec.createByCodecName(codecName)
                val thread = HandlerThread("SurfaceEncoder", Process.THREAD_PRIORITY_URGENT_DISPLAY)
                thread.start()
                encoder = SurfaceEncoder(session, codec, thread)
                val capabilities = codec.codecInfo.getCapabilitiesForType(mime)
                val video = capabilities.videoCapabilities
                if (!video.isSizeSupported(width, height)) {
                    throw IllegalArgumentException("$codecName does not support ${width}x$height")
                }
                val fps = if (video.areSizeAndRateSupported(width, height, screenFps.toDouble())) {
                    screenFps
                } else {
                    DEFAULT_FPS
                }
                val format = format(mime, width, height, kbps, fps)
                // Variable rate encoders answer motion with bursts that the network has to queue.
                val cbr = MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR
                if (capabilities.encoderCapabilities.isBitrateModeSupported(cbr)) {
                    format.setInteger(MediaFormat.KEY_BITRATE_MODE, cbr)
                }
                encoder.start(mime, format, width, height)
                encoder
            } catch (e: Exception) {
                Log.e(TAG, "create failed", e)
                encoder?.release()
                null
            }
        }

        private fun format(mime: String, width: Int, height: Int, kbps: Int, fps: Int) =
            MediaFormat.createVideoFormat(mime, width, height).apply {
                setInteger(
                    MediaFormat.KEY_COLOR_FORMAT,
                    MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface
                )
                setInteger(MediaFormat.KEY_BIT_RATE, kbps * 1000)
                setInteger(MediaFormat.KEY_FRAME_RATE, fps)
                setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, KEY_FRAME_INTERVAL_S)
                setLong(MediaFormat.KEY_REPEAT_PREVIOUS_FRAME_AFTER, REPEAT_AFTER_US)
                setInteger(MediaFormat.KEY_PRIORITY, 0) // realtime
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    setInteger(MediaFormat.KEY_LATENCY, 0)
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
                }
            }
    }
}

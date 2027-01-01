package com.carriez.flutter_hbb

import android.graphics.SurfaceTexture
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLExt
import android.opengl.GLES11Ext
import android.opengl.GLES20
import android.os.Handler
import android.view.Surface
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Keeps the newest picture of the screen on the GPU and copies it to an encoder when asked to.
 *
 * Without it every picture that the system draws gets encoded, and one that is left out is gone
 * even if it was the last one. Everything here runs on the thread of [handler].
 */
class LatestPicture(
    private val output: Surface,
    width: Int,
    height: Int,
    handler: Handler,
    onNewPicture: () -> Unit,
    private val onError: (String) -> Unit,
) {
    private val display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
    private var context = EGL14.EGL_NO_CONTEXT
    private var window = EGL14.EGL_NO_SURFACE
    private val texture: SurfaceTexture
    private val transform = FloatArray(16)
    private val transformLocation: Int
    private var released = false

    /** What the system has to draw the screen into. */
    val input: Surface

    /** True while there is a picture that [copyToOutput] has not delivered. */
    var isNew = false
        private set

    init {
        createContext()
        GLES20.glViewport(0, 0, width, height)
        val program = GLES20.glCreateProgram()
        GLES20.glAttachShader(program, compile(GLES20.GL_VERTEX_SHADER, VERTEX_SHADER))
        GLES20.glAttachShader(program, compile(GLES20.GL_FRAGMENT_SHADER, FRAGMENT_SHADER))
        GLES20.glLinkProgram(program)
        GLES20.glUseProgram(program)
        transformLocation = GLES20.glGetUniformLocation(program, "transform")
        val corner = GLES20.glGetAttribLocation(program, "corner")
        val corners = ByteBuffer.allocateDirect(CORNERS.size * 4).order(ByteOrder.nativeOrder())
            .asFloatBuffer().put(CORNERS)
        corners.position(0)
        GLES20.glEnableVertexAttribArray(corner)
        GLES20.glVertexAttribPointer(corner, 2, GLES20.GL_FLOAT, false, 0, corners)
        val id = IntArray(1)
        GLES20.glGenTextures(1, id, 0)
        GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, id[0])
        for (filter in intArrayOf(GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_TEXTURE_MAG_FILTER)) {
            GLES20.glTexParameteri(
                GLES11Ext.GL_TEXTURE_EXTERNAL_OES, filter, GLES20.GL_NEAREST
            )
        }
        check(GLES20.glGetError() == GLES20.GL_NO_ERROR) { "GL setup failed" }
        texture = SurfaceTexture(id[0])
        texture.setDefaultBufferSize(width, height)
        texture.setOnFrameAvailableListener({
            // The system may still have queued this call when the texture was released.
            if (!released) update(onNewPicture)
        }, handler)
        input = Surface(texture)
    }

    private fun update(onNewPicture: () -> Unit) {
        try {
            texture.updateTexImage()
        } catch (e: RuntimeException) {
            onError("no picture: $e")
            return
        }
        isNew = true
        onNewPicture()
    }

    /** Returns the timestamp of the copy in microseconds. */
    fun copyToOutput(): Long {
        isNew = false
        texture.getTransformMatrix(transform)
        GLES20.glUniformMatrix4fv(transformLocation, 1, false, transform, 0)
        GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4)
        // Not the time the picture was drawn: that can be older than the last frame, which the
        // encoder repeats with new timestamps, and encoders ignore what goes back in time.
        val now = System.nanoTime()
        EGLExt.eglPresentationTimeANDROID(display, window, now)
        if (!EGL14.eglSwapBuffers(display, window)) {
            onError("no copy: EGL error ${EGL14.eglGetError()}")
        }
        return now / 1000
    }

    fun release() {
        released = true
        input.release()
        texture.release()
        releaseContext()
    }

    private fun createContext() {
        check(EGL14.eglInitialize(display, IntArray(2), 0, IntArray(2), 0)) { "no EGL" }
        val configs = arrayOfNulls<EGLConfig>(1)
        val count = IntArray(1)
        val wanted = intArrayOf(
            EGL14.EGL_RED_SIZE, 8, EGL14.EGL_GREEN_SIZE, 8, EGL14.EGL_BLUE_SIZE, 8,
            EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
            EGLExt.EGL_RECORDABLE_ANDROID, 1, EGL14.EGL_NONE
        )
        EGL14.eglChooseConfig(display, wanted, 0, configs, 0, 1, count, 0)
        check(count[0] > 0) { "no EGL config for encoders" }
        context = EGL14.eglCreateContext(
            display, configs[0], EGL14.EGL_NO_CONTEXT,
            intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE), 0
        )
        window = EGL14.eglCreateWindowSurface(
            display, configs[0], output, intArrayOf(EGL14.EGL_NONE), 0
        )
        if (!EGL14.eglMakeCurrent(display, window, window, context)) {
            releaseContext()
            error("no EGL surface")
        }
    }

    private fun releaseContext() {
        EGL14.eglMakeCurrent(
            display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT
        )
        EGL14.eglDestroySurface(display, window)
        EGL14.eglDestroyContext(display, context)
        EGL14.eglReleaseThread()
    }

    private fun compile(type: Int, source: String): Int {
        val shader = GLES20.glCreateShader(type)
        GLES20.glShaderSource(shader, source)
        GLES20.glCompileShader(shader)
        return shader
    }

    companion object {
        private val CORNERS = floatArrayOf(0f, 0f, 1f, 0f, 0f, 1f, 1f, 1f)
        private const val VERTEX_SHADER = """
            uniform mat4 transform;
            attribute vec2 corner;
            varying vec2 position;
            void main() {
                gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
                position = (transform * vec4(corner, 0.0, 1.0)).xy;
            }
        """
        private const val FRAGMENT_SHADER = """
            #extension GL_OES_EGL_image_external : require
            precision mediump float;
            uniform samplerExternalOES picture;
            varying highp vec2 position;
            void main() {
                gl_FragColor = texture2D(picture, position);
            }
        """
    }
}

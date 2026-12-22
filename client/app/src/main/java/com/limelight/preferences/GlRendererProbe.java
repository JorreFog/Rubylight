package com.limelight.preferences;

import android.content.Context;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLSurface;
import android.opengl.GLES20;
import android.os.Build;

import androidx.annotation.VisibleForTesting;

import com.limelight.LimeLog;

import java.util.concurrent.Executor;
import java.util.function.Supplier;

/**
 * Reads GL_RENDERER again after an Android update without a surface on screen, so the start needn't wait for it. A
 * device's first reading stays with the PC list, whose surface works everywhere.
 */
public final class GlRendererProbe {
    private GlRendererProbe() {
    }

    /** Reads the renderer in the background when it was last read before an Android update. */
    public static void refreshAfterUpdate(Context context) {
        refreshAfterUpdate(context.getApplicationContext(), task -> new Thread(task, "GL renderer").start(),
                GlRendererProbe::read);
    }

    @VisibleForTesting
    static void refreshAfterUpdate(Context app, Executor worker, Supplier<String> reader) {
        if (GlPreferences.readPreferences(app).savedFingerprint.equals(Build.FINGERPRINT)) return;
        worker.execute(() -> {
            String renderer;
            try {
                renderer = reader.get();
            } catch (RuntimeException e) {
                LimeLog.warning("GL renderer could not be read: " + e);
                renderer = null;
            }
            // Without an answer the known renderer stays, and the next start asks again.
            if (renderer == null || renderer.isEmpty()) return;
            GlPreferences saved = GlPreferences.readPreferences(app);
            saved.glRenderer = renderer;
            saved.savedFingerprint = Build.FINGERPRINT;
            saved.writePreferences();
            LimeLog.info("Fetched GL Renderer after an Android update: " + renderer);
        });
    }

    private static String read() {
        EGLDisplay display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
        int[] version = new int[2];
        if (display == EGL14.EGL_NO_DISPLAY || !EGL14.eglInitialize(display, version, 0, version, 1)) return null;
        EGLContext context = EGL14.EGL_NO_CONTEXT;
        EGLSurface surface = EGL14.EGL_NO_SURFACE;
        try {
            EGLConfig[] configs = new EGLConfig[1];
            int[] count = new int[1];
            int[] wanted = {EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
                    EGL14.EGL_SURFACE_TYPE, EGL14.EGL_PBUFFER_BIT, EGL14.EGL_NONE};
            if (!EGL14.eglChooseConfig(display, wanted, 0, configs, 0, 1, count, 0) || count[0] <= 0) return null;
            context = EGL14.eglCreateContext(display, configs[0], EGL14.EGL_NO_CONTEXT,
                    new int[] {EGL14.EGL_CONTEXT_CLIENT_VERSION, 2, EGL14.EGL_NONE}, 0);
            surface = EGL14.eglCreatePbufferSurface(display, configs[0],
                    new int[] {EGL14.EGL_WIDTH, 1, EGL14.EGL_HEIGHT, 1, EGL14.EGL_NONE}, 0);
            if (context == EGL14.EGL_NO_CONTEXT || surface == EGL14.EGL_NO_SURFACE
                    || !EGL14.eglMakeCurrent(display, surface, surface, context)) return null;
            return GLES20.glGetString(GLES20.GL_RENDERER);
        } finally {
            EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT);
            if (surface != EGL14.EGL_NO_SURFACE) EGL14.eglDestroySurface(display, surface);
            if (context != EGL14.EGL_NO_CONTEXT) EGL14.eglDestroyContext(display, context);
            EGL14.eglReleaseThread();
            // No eglTerminate: Android's own views draw on the same display.
        }
    }
}

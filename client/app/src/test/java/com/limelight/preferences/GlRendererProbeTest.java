package com.limelight.preferences;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;
import static org.junit.Assert.fail;

import android.app.Application;
import android.os.Build;

import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

/** The renderer known from before an Android update stays in use until the new reading is in. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 33, application = Application.class)
public class GlRendererProbeTest {
    private Application app;

    @Before
    public void setUp() {
        app = RuntimeEnvironment.getApplication();
        save("Adreno (TM) 740", "before the update");
    }

    private void save(String renderer, String fingerprint) {
        GlPreferences saved = GlPreferences.readPreferences(app);
        saved.glRenderer = renderer;
        saved.savedFingerprint = fingerprint;
        assertTrue(saved.writePreferences());
    }

    private void saved(String renderer, String fingerprint) {
        GlPreferences saved = GlPreferences.readPreferences(app);
        assertEquals(renderer, saved.glRenderer);
        assertEquals(fingerprint, saved.savedFingerprint);
    }

    @Test
    public void anAndroidUpdateReadsTheRendererAgain() {
        GlRendererProbe.refreshAfterUpdate(app, Runnable::run, () -> "Adreno (TM) 741");
        saved("Adreno (TM) 741", Build.FINGERPRINT);
        GlRendererProbe.refreshAfterUpdate(app, Runnable::run, () -> {
            fail("read once per Android version");
            return null;
        });
    }

    @Test
    public void aReadingThatFailsKeepsTheKnownRendererAndIsTriedAgain() {
        GlRendererProbe.refreshAfterUpdate(app, Runnable::run, () -> null);
        saved("Adreno (TM) 740", "before the update");
        GlRendererProbe.refreshAfterUpdate(app, Runnable::run, () -> {
            throw new IllegalArgumentException("no EGL");
        });
        saved("Adreno (TM) 740", "before the update");
    }
}

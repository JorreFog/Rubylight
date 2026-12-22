/** What calls on this device do to Microphone only: muted from the first one's start to the last one's end. */
package com.limelight.mic;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;
import static org.robolectric.Shadows.shadowOf;

import android.app.Application;
import android.app.Notification;
import android.app.NotificationManager;
import android.media.AudioManager;
import android.os.Looper;

import com.limelight.R;
import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.time.Duration;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class MicOnlyCallTest {
    private final MicOnlyService service = Robolectric.buildService(MicOnlyService.class).create().get();
    private final AudioManager audio = service.getSystemService(AudioManager.class);
    private final MicOnlySession session = new MicOnlySession();
    private final NvConnection connection = new NvConnection(null, new ComputerDetails.AddressTuple("192.0.2.1", 47989),
            47984, "device", new StreamConfiguration.Builder().build(), null, null);

    @Before
    public void start() {
        ReflectionHelpers.setField(service, "session", session);
        ReflectionHelpers.setField(service, "connection", connection);
    }

    @After
    public void stop() {
        audio.setMode(AudioManager.MODE_NORMAL);
        // Never started, so there is nothing to close.
        ReflectionHelpers.setField(service, "connection", null);
        service.onDestroy();
    }

    private void watchCalls() {
        ReflectionHelpers.callInstanceMethod(service, "watchCalls");
    }

    /** The next look at the mode, as Android below 12 needs it. */
    private void mode(int mode) {
        audio.setMode(mode);
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(1));
    }

    private void assertSaid(int title) {
        Notification said = shadowOf(service.getSystemService(NotificationManager.class)).getNotification(0x4d49);
        assertEquals(service.getString(title), said.extras.getCharSequence(Notification.EXTRA_TITLE).toString());
    }

    @Test
    public void ringingNeverTurnsItOnDuringACall() {
        session.connected();
        watchCalls();
        assertFalse(connection.isMicrophoneMuted());
        // Voice chat, the phone rings and is answered, rings again with another call, then the voice chat goes on.
        for (int mode : new int[] {AudioManager.MODE_IN_COMMUNICATION, AudioManager.MODE_RINGTONE,
                AudioManager.MODE_IN_CALL, AudioManager.MODE_RINGTONE, AudioManager.MODE_IN_COMMUNICATION}) {
            mode(mode);
            assertTrue("mode " + mode, connection.isMicrophoneMuted());
            assertSaid(R.string.mic_only_paused_call);
        }
        mode(AudioManager.MODE_NORMAL);
        assertFalse("the last call has ended", connection.isMicrophoneMuted());
        assertSaid(R.string.mic_only_on);
    }

    /** The microphone starts with the connection, before the service hears that it is up. */
    @Test
    public void aCallThatIsOnMutesItBeforeItIsConnected() {
        audio.setMode(AudioManager.MODE_IN_COMMUNICATION);
        watchCalls();
        assertEquals(MicOnlySession.Phase.CONNECTING, session.phase());
        assertTrue(connection.isMicrophoneMuted());
        mode(AudioManager.MODE_NORMAL);
        assertFalse(connection.isMicrophoneMuted());
    }

    @Test
    public void anAnsweredPhoneIsNoticedAtOnce() {
        session.connected();
        watchCalls();
        mode(AudioManager.MODE_RINGTONE);
        assertFalse("ringing alone is no call", connection.isMicrophoneMuted());
        audio.setMode(AudioManager.MODE_IN_CALL);
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(100));
        assertTrue(connection.isMicrophoneMuted());
    }
}

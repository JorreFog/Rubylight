package com.limelight.nativeapi;

import static org.junit.Assert.assertEquals;

import android.app.Application;
import android.content.Context;

import com.limelight.R;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

/** A refused change to the running session: the player's language where the code tells, else the PC's words. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 33, application = Application.class, qualifiers = "de")
public class SessionErrorTextTest {
    private final Context context = RuntimeEnvironment.getApplication();

    private String text(String code, String message) {
        return SessionErrorText.of(context, new NativeApiException(NativeApiException.Kind.API, message, 409, code, null, 0));
    }

    @Test
    public void aKnownCodeIsSaidInThePlayersLanguage() {
        assertEquals("Der PC ist beschäftigt. Versuche es gleich noch einmal.",
                text("session_busy", "A launch or a stop is in progress. Try again in a moment."));
        assertEquals(context.getString(R.string.session_error_no_session), text("no_session", "There is no session."));
        assertEquals(context.getString(R.string.session_error_not_owner),
                text("not_session_owner", "This session belongs to another device."));
        assertEquals(context.getString(R.string.session_error_guests_watching),
                text("host_in_use", SessionErrorText.GUESTS_WATCHING));
        assertEquals(context.getString(R.string.native_error_unreachable), SessionErrorText.of(context,
                new NativeApiException(NativeApiException.Kind.NETWORK, "connection refused")));
    }

    @Test
    public void aMissingPermissionIsNamedByThePc() {
        String words = "Turn on Launch apps for this device in the Rubylight console.";
        assertEquals(context.getString(R.string.session_error_permission) + "\n\n" + words, text("permission_required", words));
        assertEquals(context.getString(R.string.session_error_permission), text("permission_required", null));
    }

    @Test
    public void whatOnlyThePcCanSayStaysInItsWords() {
        assertEquals("The display driver did not start.", text("host_in_use", "The display driver did not start."));
        assertEquals("Something new.", text("a_code_of_a_newer_host", "Something new."));
        assertEquals(context.getString(R.string.native_error_generic), text(null, null));
    }
}

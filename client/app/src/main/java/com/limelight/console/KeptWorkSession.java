/** Carries a Workstation session from a home screen that Android recreates to the one that replaces it. */
package com.limelight.console;

import android.app.Activity;
import android.os.Handler;
import android.os.Looper;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;
import androidx.lifecycle.ViewModel;
import androidx.lifecycle.ViewModelProvider;
import androidx.lifecycle.ViewModelStoreOwner;

import com.limelight.workstation.WorkSessionController;

/**
 * The new screen finds its PCs only after a moment. Until it shows the session's PC again the session is paused here, as
 * under a file picker: attached, with nothing shown, played, recorded or sent. It ends when the new screen is in front
 * for as long as Home waits for a PC and doesn't show this one, or when the screen goes for good.
 */
public final class KeptWorkSession extends ViewModel {
    static final long WAIT_MS = HostFeed.WAIT_LIMIT_MS;

    static final class Held {
        final WorkSessionController controller;
        final String uuid;
        final HomeDestinations.SessionHost host;

        Held(WorkSessionController controller, String uuid, HomeDestinations.SessionHost host) {
            this.controller = controller;
            this.uuid = uuid;
            this.host = host;
        }
    }

    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Runnable end = this::end;
    @Nullable private Held held;
    /** Android's question for a permission was in front of the screen that went; its answer comes to the new one. */
    private boolean answerDue;

    static KeptWorkSession of(@NonNull Activity activity) {
        return new ViewModelProvider((ViewModelStoreOwner) activity).get(KeptWorkSession.class);
    }

    void keep(@NonNull Held session, boolean askingForPermission) {
        end();
        held = session;
        answerDue = askingForPermission;
    }

    boolean isAnswerDue() {
        return answerDue;
    }

    void answered() {
        answerDue = false;
    }

    /** The new screen is in front: from now on the time counts. */
    void screenResumed() {
        handler.removeCallbacks(end);
        if (held != null) handler.postDelayed(end, WAIT_MS);
    }

    /** A file picker or permission dialog is in front of the new screen: the session waits for the answer. */
    void hold() {
        handler.removeCallbacks(end);
    }

    /** The session of this PC, no longer kept here. One of another PC ends. */
    @Nullable
    Held take(@NonNull String uuid) {
        Held session = held;
        if (session == null) return null;
        if (!session.uuid.equals(uuid)) {
            end();
            return null;
        }
        held = null;
        handler.removeCallbacks(end);
        return session;
    }

    void end() {
        handler.removeCallbacks(end);
        Held session = held;
        held = null;
        answerDue = false;
        if (session != null) session.controller.release();
    }

    @Override
    protected void onCleared() {
        end();
    }
}

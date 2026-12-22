package com.limelight.console;

import android.app.Activity;

import androidx.appcompat.app.AlertDialog;

import com.google.android.material.dialog.MaterialAlertDialogBuilder;
import com.limelight.R;
import com.limelight.ui.NavigationDialogBuilder;

/** What the player is told when waking a PC does not work out: a dialog a controller can reach, with Try again. */
final class WakeFeedback {
    private WakeFeedback() {
    }

    /**
     * The PC did not come online in time; {@code away} says why when it was woken from another network, else null.
     * The dialog shown, null when the page is closing.
     */
    static AlertDialog timedOut(Activity activity, String hostName, String away, Runnable retry) {
        return show(activity, hostName, away != null ? away
                : activity.getString(R.string.console_wake_timeout, hostName), retry);
    }

    /** The wake packet could not be sent (no network), or there is no MAC address to send it to. The dialog shown, null when the page is closing. */
    static AlertDialog failed(Activity activity, String hostName, int message, Runnable retry) {
        return show(activity, hostName, activity.getString(message), retry);
    }

    /** A failure in words of its own, without a way to try again. The dialog shown, null when the page is closing. */
    static AlertDialog said(Activity activity, String hostName, String message) {
        return show(activity, hostName, message, null);
    }

    private static AlertDialog show(Activity activity, String title, String message, Runnable retry) {
        if (activity.isFinishing() || activity.isDestroyed()) {
            return null;
        }
        MaterialAlertDialogBuilder builder = new NavigationDialogBuilder(activity).setTitle(title).setMessage(message);
        if (retry == null) {
            builder.setPositiveButton(android.R.string.ok, null);
        } else {
            builder.setNegativeButton(android.R.string.cancel, null)
                    .setPositiveButton(R.string.pair_try_again, (dialog, which) -> retry.run());
        }
        return builder.show();
    }
}

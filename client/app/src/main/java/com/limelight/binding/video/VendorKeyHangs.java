package com.limelight.binding.video;

import android.content.Context;
import android.content.SharedPreferences;
import android.media.MediaFormat;
import android.os.Build;

import com.limelight.LimeLog;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.Map;

/**
 * Decoders that hung with their low-latency keys, also after a reset, and then ran well without
 * them: the next streams start such a decoder without the keys. One record per decoder name and MIME
 * type, in a preferences file of its own, for one system build. A system update drops every record,
 * because it may bring another decoder; an app update keeps them, or every update would bring the hang
 * back (nightjar#243). Users can inspect and clear records from Settings → Advanced → Compatibility
 * when at least one decoder is recorded.
 */
public final class VendorKeyHangs {
    static final String PREFS = "vendor-key-hangs";
    static final String STAMP = "stamp";
    /**
     * Android's own low-latency flag as a record lists it. A record without it names a decoder that ran
     * well with the flag once its vendor keys were gone, and keeps it: every record up to 8.0.1.
     */
    static final String ANDROID_FLAG = MediaFormat.KEY_LOW_LATENCY + "=1";
    private static final String SEPARATOR = ", ";

    private VendorKeyHangs() {}

    /**
     * The record's name: the decoder and the MIME type it decodes, not the stream's depth or HDR. A
     * hang in an HDR Main10 stream drops the keys for SDR on that decoder too: the TCL C6K hung in both,
     * and the user is spared a second hang.
     */
    static String key(String decoderName, String mimeType) {
        return decoderName + "|" + mimeType;
    }

    /** What the records hold for: this system build. */
    static String stamp() {
        return Build.FINGERPRINT;
    }

    /** Whether a stored stamp is of this system build; up to 8.0.1 the app's version code came first. */
    private static boolean ofThisBuild(String stored) {
        if (stored == null) return false;
        return stamp().equals(stored) || stored.matches("\\d+\\|.*") && stamp().equals(stored.substring(stored.indexOf('|') + 1));
    }

    /** The keys the decoder of this key hung with in an earlier stream, or null without a record. */
    static List<String> recorded(Context context, String key) {
        String keys = prefs(context).getString(key, null);
        if (keys == null) return null;
        return keys.isEmpty() ? new ArrayList<>() : new ArrayList<>(Arrays.asList(keys.split(SEPARATOR)));
    }

    /** Whether at least one decoder currently has low-latency keys suppressed after a hang. */
    public static boolean hasRecords(Context context) {
        return !recordedDecoders(context).isEmpty();
    }

    /** Sorted {@code decoder|mime} keys currently suppressed after a hang. */
    public static List<String> recordedDecoders(Context context) {
        List<String> decoders = new ArrayList<>();
        for (Map.Entry<String, ?> entry : prefs(context).getAll().entrySet()) {
            String key = entry.getKey();
            if (!STAMP.equals(key) && entry.getValue() instanceof String) {
                decoders.add(key);
            }
        }
        Collections.sort(decoders);
        return decoders;
    }

    /** Clears all recorded hang quarantines so the low-latency keys are tried again on the next stream. */
    public static void clear(Context context) {
        SharedPreferences prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        prefs.edit().clear().putString(STAMP, stamp()).apply();
    }

    /** Records that the decoder of this key hung with these keys and ran well without them. */
    static void record(Context context, String key, List<String> keys) {
        prefs(context).edit().putString(key, String.join(SEPARATOR, keys)).apply();
    }

    private static SharedPreferences prefs(Context context) {
        SharedPreferences prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        String stamp = stamp();
        String stored = prefs.getString(STAMP, null);
        if (stamp.equals(stored)) return prefs;
        if (ofThisBuild(stored)) {
            prefs.edit().putString(STAMP, stamp).apply();
            return prefs;
        }
        if (prefs.getAll().size() > (stored == null ? 0 : 1)) {
            LimeLog.info("Decoders that hung with their low-latency keys get them again after a system update");
        }
        prefs.edit().clear().putString(STAMP, stamp).apply();
        return prefs;
    }
}

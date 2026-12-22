package com.limelight.preferences;

import android.content.Context;
import android.content.SharedPreferences;
import android.preference.PreferenceManager;
import android.text.format.DateUtils;

import com.limelight.R;

/** The word at a stream's start that this network may charge for data: once a day, with the setting that limits it. */
public final class MeteredNotice {
    private static final String PREFS = "stream_hints";
    private static final String TOLD_AT = "metered_told_at";

    private MeteredNotice() {
    }

    /** The notice for a stream that starts on a metered network now, or null when it was already told today. */
    public static String take(Context context, PreferenceConfiguration config) {
        SharedPreferences hints = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        if (DateUtils.isToday(hints.getLong(TOLD_AT, 0))) return null;
        hints.edit().putLong(TOLD_AT, System.currentTimeMillis()).apply();
        String notice = context.getString(R.string.conn_metered);
        return capHelps(context, config)
                ? notice + " " + context.getString(R.string.conn_metered_cap, context.getString(R.string.title_mobile_bitrate))
                : notice;
    }

    /** The cap isn't set, acts on this network and has its row in Settings here. */
    private static boolean capHelps(Context context, PreferenceConfiguration config) {
        return config.mobileBitrateLimit == 0 && config.layers != null
                && config.layers.network == StreamLayers.Network.MOBILE
                && SettingRules.mobileBitrateShown(context, PreferenceManager.getDefaultSharedPreferences(context));
    }
}

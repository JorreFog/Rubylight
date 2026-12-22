package com.limelight.binding.input.haptics;

import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.hardware.usb.UsbDevice;
import android.hardware.usb.UsbManager;
import android.os.Build;

import androidx.core.content.ContextCompat;

import com.limelight.LimeLog;
import com.limelight.preferences.PreferenceConfiguration;

import java.util.HashMap;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;

/**
 * Android's question about USB access for a controller whose motors need it ({@link UsbRumbleCompanion}). It is asked on
 * Nightjar's own pages, once per plugging in, so it doesn't come up over the start of a stream; the companion finds the
 * access there. Main thread only.
 */
public final class RumbleUsbPermission {
    /** The device names already asked about; a controller that is plugged in again gets a new one. */
    private static final Set<String> asked = new HashSet<>();

    private final Context app;
    private BroadcastReceiver attached;

    public RumbleUsbPermission(Context context) {
        app = context.getApplicationContext();
    }

    /** The page is in front: asks now, and for a controller plugged in while it stays there. */
    public void resume() {
        if (attached != null) return;
        attached = new BroadcastReceiver() {
            @Override public void onReceive(Context context, Intent intent) { askOnce(); }
        };
        ContextCompat.registerReceiver(app, attached, new IntentFilter(UsbManager.ACTION_USB_DEVICE_ATTACHED),
                ContextCompat.RECEIVER_NOT_EXPORTED);
        askOnce();
    }

    public void pause() {
        if (attached == null) return;
        app.unregisterReceiver(attached);
        attached = null;
    }

    private void askOnce() {
        UsbManager usb = (UsbManager) app.getSystemService(Context.USB_SERVICE);
        if (usb == null) return;
        Map<String, UsbDevice> waiting = new HashMap<>();
        Set<String> present = new HashSet<>();
        try {
            for (UsbDevice device : usb.getDeviceList().values()) {
                if (!GameSirHidRumbleSink.matches(device)) continue;
                present.add(device.getDeviceName());
                if (!usb.hasPermission(device)) waiting.put(device.getDeviceName(), device);
            }
        } catch (RuntimeException e) {
            LimeLog.warning("USB devices could not be listed for rumble: " + e.getMessage());
            return;
        }
        asked.retainAll(present);
        waiting.keySet().removeAll(asked);
        if (waiting.isEmpty() || PreferenceConfiguration.readPreferences(app).disableRumble) return;
        for (UsbDevice device : waiting.values()) {
            asked.add(device.getDeviceName());
            request(app, usb, device);
        }
    }

    /** Asks for access to {@code device}; a running {@link UsbRumbleCompanion} hears the answer. */
    static void request(Context app, UsbManager usb, UsbDevice device) {
        int flags = PendingIntent.FLAG_UPDATE_CURRENT;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            flags |= PendingIntent.FLAG_MUTABLE;
        }
        Intent intent = new Intent(UsbRumbleCompanion.ACTION_RUMBLE_USB_PERMISSION);
        intent.setPackage(app.getPackageName());
        PendingIntent answer = PendingIntent.getBroadcast(app, device.getDeviceId(), intent, flags);
        try {
            usb.requestPermission(device, answer);
        } catch (RuntimeException e) {
            LimeLog.warning("Rumble companion USB permission request failed: " + e.getMessage());
        }
    }

    static void resetForTests() {
        asked.clear();
    }
}

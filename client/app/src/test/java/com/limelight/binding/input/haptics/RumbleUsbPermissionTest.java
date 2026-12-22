package com.limelight.binding.input.haptics;

import static org.junit.Assert.assertEquals;
import static org.robolectric.Shadows.shadowOf;

import android.app.Application;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.hardware.usb.UsbConfiguration;
import android.hardware.usb.UsbDevice;
import android.hardware.usb.UsbInterface;
import android.hardware.usb.UsbManager;

import com.limelight.binding.input.ControllerHandler;
import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.preferences.PreferenceConfiguration;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.Implementation;
import org.robolectric.annotation.Implements;
import org.robolectric.shadow.api.Shadow;
import org.robolectric.shadows.ShadowUsbManager;
import org.robolectric.util.ReflectionHelpers;

import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.TimeUnit;

/** When Android's question about a controller's USB access comes up: on Nightjar's pages, not over a stream's start. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 33, application = Application.class, shadows = RumbleUsbPermissionTest.AskedUsb.class)
public class RumbleUsbPermissionTest {
    @Implements(UsbManager.class)
    public static class AskedUsb extends ShadowUsbManager {
        static final List<String> asked = new CopyOnWriteArrayList<>();

        @Implementation
        protected void requestPermission(UsbDevice device, PendingIntent answer) {
            asked.add(device.getDeviceName());
        }
    }

    private Application app;
    private UsbManager usb;

    @Before
    public void setUp() {
        app = RuntimeEnvironment.getApplication();
        usb = (UsbManager) app.getSystemService(Context.USB_SERVICE);
        AskedUsb.asked.clear();
        RumbleUsbPermission.resetForTests();
    }

    @After
    public void tearDown() {
        RumbleUsbPermission.resetForTests();
    }

    private UsbDevice plugIn(String name, boolean allowed) {
        UsbDevice device = Shadow.newInstanceOf(UsbDevice.class);
        ReflectionHelpers.setField(device, "mName", name);
        ReflectionHelpers.setField(device, "mVendorId", 0x3537);
        ReflectionHelpers.setField(device, "mProductId", 0x0112);
        ReflectionHelpers.setField(device, "mConfigurations", new UsbConfiguration[0]);
        ReflectionHelpers.setField(device, "mInterfaces", new UsbInterface[0]);
        shadowOf(usb).addOrUpdateUsbDevice(device, allowed);
        return device;
    }

    @Test
    public void aPageAsksOncePerPluggingIn() {
        UsbDevice first = plugIn("/dev/bus/usb/001/002", false);
        RumbleUsbPermission page = new RumbleUsbPermission(app);
        page.resume();
        assertEquals(Collections.singletonList("/dev/bus/usb/001/002"), AskedUsb.asked);
        // The question itself covers the page; coming back, refused or not, asks no more.
        page.pause();
        page.resume();
        new RumbleUsbPermission(app).resume();
        assertEquals(1, AskedUsb.asked.size());

        page.pause();
        shadowOf(usb).removeUsbDevice(first);
        plugIn("/dev/bus/usb/001/003", false);
        page.resume();
        assertEquals(Arrays.asList("/dev/bus/usb/001/002", "/dev/bus/usb/001/003"), AskedUsb.asked);
    }

    @Test
    public void aControllerWithAccessIsNotAskedAbout() {
        plugIn("/dev/bus/usb/001/002", true);
        new RumbleUsbPermission(app).resume();
        assertEquals(Collections.emptyList(), AskedUsb.asked);
    }

    @Test
    @Config(shadows = com.limelight.PcViewLifecycleTest.NoNativeMoonBridge.class,
            instrumentedPackages = "com.limelight.nvstream.jni")
    public void aStreamAsksOnlyForWhatIsPluggedInMeanwhileOrLookedFor() throws Exception {
        plugIn("/dev/bus/usb/001/002", false);
        NvConnection conn = new NvConnection(null, new ComputerDetails.AddressTuple("127.0.0.1", 47989), 47984,
                "test", new StreamConfiguration.Builder().build(), null, null);
        ControllerHandler handler = new ControllerHandler(
                Robolectric.buildActivity(android.app.Activity.class).create().get(), conn, null, new PreferenceConfiguration()) {
            @Override public short findUniqueInputSlotForUsb(int vendorId, int productId) {
                return 0;
            }
        };
        UsbRumbleCompanion companion = new UsbRumbleCompanion(app, handler, d -> false);
        try {
            companion.start();
            settled(companion);
            assertEquals("not over the stream's start", Collections.emptyList(), AskedUsb.asked);

            UsbDevice late = plugIn("/dev/bus/usb/001/003", false);
            ReflectionHelpers.<BroadcastReceiver>getField(companion, "usbReceiver").onReceive(app,
                    new Intent(UsbManager.ACTION_USB_DEVICE_ATTACHED).putExtra(UsbManager.EXTRA_DEVICE, late));
            settled(companion);
            assertEquals(Collections.singletonList("/dev/bus/usb/001/003"), AskedUsb.asked);

            companion.askForAccess();
            companion.askForAccess();
            settled(companion);
            assertEquals("the haptics sheet asks about the rest, once",
                    Arrays.asList("/dev/bus/usb/001/003", "/dev/bus/usb/001/002"), AskedUsb.asked);
        } finally {
            companion.stop();
            handler.destroy();
        }
    }

    private static void settled(UsbRumbleCompanion companion) throws Exception {
        ReflectionHelpers.<ExecutorService>getField(companion, "ioExecutor").submit(() -> { }).get(5, TimeUnit.SECONDS);
    }
}

package com.limelight.binding.input;

import android.app.Application;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

import static org.junit.Assert.*;

/** The PC's rumble, trigger and light values on their own thread: newest per controller, stops never overtaken. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 34, application = Application.class)
public class ControllerHostOutputsTest {
    private static final byte RIGHT = 0x04, LEFT = 0x08;

    /** Writes down what it gets; its first rumble blocks until the test lets it go. */
    private static final class SlowSink implements ControllerHostOutputs.Sink {
        final List<String> got = Collections.synchronizedList(new ArrayList<>());
        final CountDownLatch entered = new CountDownLatch(1), released = new CountDownLatch(1);
        volatile Thread thread;

        @Override public void stopAllRumble() { got.add("stop all"); }

        @Override public void rumble(short controllerNumber, short low, short high) {
            thread = Thread.currentThread();
            got.add("rumble " + controllerNumber + " " + low + " " + high);
            entered.countDown();
            try {
                released.await(10, TimeUnit.SECONDS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }

        @Override public void rumbleTriggers(short controllerNumber, short left, short right) {
            got.add("triggers " + controllerNumber + " " + left + " " + right);
        }

        @Override public void adaptiveTriggers(short controllerNumber, byte eventFlags, byte typeLeft, byte typeRight,
                                               byte[] left, byte[] right) {
            got.add("effects " + controllerNumber + " " + eventFlags + " " + typeLeft + Arrays.toString(left)
                    + " " + typeRight + Arrays.toString(right));
        }

        @Override public void led(short controllerNumber, byte r, byte g, byte b) {
            got.add("light " + controllerNumber + " " + r + " " + g + " " + b);
        }
    }

    private final SlowSink sink = new SlowSink();
    private final ControllerHostOutputs outputs = new ControllerHostOutputs(sink);

    @After
    public void tearDown() {
        sink.released.countDown();
        outputs.quit();
    }

    /** Controller 0's first rumble is in the device and stays there. */
    private void blockInTheFirstRumble() throws InterruptedException {
        outputs.rumble((short) 0, (short) 100, (short) 100);
        assertTrue("the first rumble was reached", sink.entered.await(10, TimeUnit.SECONDS));
    }

    /** Lets the device go on and returns what it got once everything so far is out. */
    private List<String> release() throws InterruptedException {
        CountDownLatch done = new CountDownLatch(1);
        outputs.post(done::countDown);
        sink.released.countDown();
        assertTrue(done.await(10, TimeUnit.SECONDS));
        return new ArrayList<>(sink.got);
    }

    @Test
    public void aStopWaitingBehindASlowRumbleIsTheNextThingTheMotorGets() throws Exception {
        blockInTheFirstRumble();
        outputs.rumble((short) 0, (short) 200, (short) 200);
        outputs.rumble((short) 1, (short) 50, (short) 0);
        outputs.rumble((short) 0, (short) 300, (short) 300);
        outputs.rumble((short) 0, (short) 0, (short) 0);
        assertEquals(Arrays.asList("rumble 0 100 100", "rumble 0 0 0", "rumble 1 50 0"), release());
        assertEquals(ControllerHostOutputs.NAME, sink.thread.getName());
    }

    @Test
    public void eachKindKeepsItsNewestValueAndMotorsGoBeforeLights() throws Exception {
        blockInTheFirstRumble();
        outputs.led((short) 0, (byte) 1, (byte) 1, (byte) 1);
        outputs.rumbleTriggers((short) 0, (short) 7, (short) 7);
        outputs.led((short) 0, (byte) 2, (byte) 3, (byte) 4);
        outputs.rumbleTriggers((short) 0, (short) 0, (short) 9);
        outputs.rumble((short) 1, (short) 5, (short) 6);
        assertEquals(Arrays.asList("rumble 0 100 100", "triggers 0 0 9", "rumble 1 5 6", "light 0 2 3 4"), release());
    }

    @Test
    public void anEffectForOneTriggerDoesNotDropTheOthers() throws Exception {
        blockInTheFirstRumble();
        outputs.adaptiveTriggers((short) 0, LEFT, (byte) 1, (byte) 0, new byte[] {1}, new byte[] {0});
        outputs.adaptiveTriggers((short) 0, RIGHT, (byte) 0, (byte) 2, new byte[] {0}, new byte[] {2});
        outputs.adaptiveTriggers((short) 0, LEFT, (byte) 3, (byte) 0, new byte[] {3}, new byte[] {0});
        assertEquals(Arrays.asList("rumble 0 100 100", "effects 0 12 3[3] 2[2]"), release());
    }

    @Test
    public void stoppingAllDropsOlderRumbleAndLetsNewerPlay() throws Exception {
        blockInTheFirstRumble();
        outputs.rumble((short) 0, (short) 200, (short) 200);
        outputs.rumbleTriggers((short) 0, (short) 20, (short) 20);
        outputs.led((short) 0, (byte) 1, (byte) 2, (byte) 3);
        outputs.stopAllRumble();
        outputs.rumble((short) 0, (short) 300, (short) 300);
        assertEquals(Arrays.asList("rumble 0 100 100", "light 0 1 2 3", "stop all", "rumble 0 300 300"), release());
    }

    @Test
    public void aRefusedCallDoesNotEndTheThread() throws Exception {
        sink.released.countDown();
        outputs.post(() -> { throw new SecurityException("no vibrator for you"); });
        outputs.rumble((short) 0, (short) 1, (short) 1);
        assertEquals(Collections.singletonList("rumble 0 1 1"), release());
    }

    @Test
    public void nothingPlaysAfterTheEnd() throws Exception {
        blockInTheFirstRumble();
        outputs.rumble((short) 0, (short) 200, (short) 200);
        outputs.quit();
        outputs.rumble((short) 0, (short) 300, (short) 300);
        outputs.stopAllRumble();
        sink.released.countDown();
        sink.thread.join(5000);
        assertFalse("the thread outlived the stream", sink.thread.isAlive());
        assertEquals(Collections.singletonList("rumble 0 100 100"), sink.got);
    }
}

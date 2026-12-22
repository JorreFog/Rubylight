package com.limelight.computers;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;

import android.app.Application;

import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.NightjarJni;
import com.limelight.nvstream.wol.WakeRelayKeys;

import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;

import java.io.IOException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;

/** A wake from a page with its own wait: when a relay is asked beside the packets, and for how long. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class RelaySenderTest {
    private static final WakeRelayKeys.Kept RELAY = WakeRelayKeys.Kept.parse("{\"relays\":[{\"name\":\"Pi\"}]}");

    private final List<String> events = new ArrayList<>();
    private final ComputerDetails pc = new ComputerDetails();
    private AwayWake.Seen seen = new AwayWake.Seen(RELAY, false);
    private IOException noRoute;
    private long next = 1;

    private final RelaySender sender = new RelaySender(host -> {
        events.add("packets");
        if (noRoute != null) throw noRoute;
    }, host -> seen, new AwayWakeFlow.Relay() {
        @Override public long create() { return next++; }
        @Override public void cancel(long id) { events.add("cancel " + id); }
        @Override public String request(long id, String bundle, NightjarJni.WakeRelayListener listener) {
            events.add("relay " + id);
            return "{\"outcome\":\"sent_no_answer\"}";
        }
    }, Runnable::run);

    @Before public void setUp() {
        pc.uuid = "tower";
        pc.state = ComputerDetails.State.OFFLINE;
    }

    @Test public void fromAwayOneWaitAsksARelayOnceAndEndsItsRequest() throws Exception {
        sender.began();
        sender.send(pc);
        sender.send(pc);
        assertEquals(Arrays.asList("relay 1", "packets", "packets"), events);
        sender.ended();
        assertEquals("cancel 1", events.get(3));

        // A packet on its way when the wait ended wakes nothing through a relay any more. The next wait does.
        sender.send(pc);
        assertEquals("packets", events.get(4));
        sender.began();
        sender.send(pc);
        assertEquals("relay 2", events.get(5));
    }

    @Test public void atHomeOrWithoutARelayOnlyThePacketsGoOut() throws Exception {
        for (AwayWake.Seen none : new AwayWake.Seen[] {new AwayWake.Seen(RELAY, true), new AwayWake.Seen(null, false),
                new AwayWake.Seen(WakeRelayKeys.Kept.parse(""), false)}) {
            seen = none;
            events.clear();
            sender.began();
            sender.send(pc);
            sender.ended();
            assertEquals(Collections.singletonList("packets"), events);
        }
    }

    @Test public void aNetworkWithoutARouteForThePacketsFailsOnlyAWakeThatHasNoRelay() throws Exception {
        noRoute = new IOException("no route");
        sender.began();
        sender.send(pc);
        assertTrue(events.contains("relay 1"));
        sender.ended();

        seen = new AwayWake.Seen(RELAY, true);
        sender.began();
        assertSame(noRoute, assertThrows(IOException.class, () -> sender.send(pc)));
    }
}

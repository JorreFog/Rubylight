package com.limelight.computers;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.content.Context;

import com.limelight.R;
import com.limelight.grid.PcGridAdapter;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.jni.NightjarPolicyJni;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.util.Arrays;
import java.util.Collections;
import java.util.List;

/** Playing away from home: when a PC counts as away, and what the player is told to do about it. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class AwayTest {
    private static final List<String> NONE = Collections.emptyList();

    private static List<AwayWake.Subnet> on(String address, int prefix) {
        return Collections.singletonList(new AwayWake.Subnet(AwayWake.ipv4(address), prefix));
    }

    @Test
    public void onlyAnotherNetworkThanThePcsHomeCountsAsAway() {
        List<String> pc = Collections.singletonList("192.168.50.20");
        assertTrue("mobile data", AwayWake.isAway(on("100.71.3.9", 32), pc, NONE));
        assertTrue("a hotel's Wi-Fi", AwayWake.isAway(on("10.20.30.5", 24), pc, NONE));
        assertFalse("at home", AwayWake.isAway(on("192.168.50.37", 24), pc, NONE));
        assertFalse("no network at all", AwayWake.isAway(Collections.emptyList(), pc, NONE));
        for (String unknown : Arrays.asList("pc.example", "100.101.102.103", "203.0.113.5", "172.32.0.1")) {
            assertFalse(unknown + " says nothing of the PC's home network",
                    AwayWake.isAway(on("10.20.30.5", 24), Collections.singletonList(unknown), NONE));
        }
        assertTrue("a listed broadcast does", AwayWake.isAway(on("10.20.30.5", 24),
                Collections.singletonList("pc.example"), Collections.singletonList("192.168.50.255")));
    }

    @Test
    public void theSharedPolicyAnswersWithTheOrdinalsTheTextsAreChosenBy() {
        int unknown = HostCapabilities.UNKNOWN.internetPlayVersion();
        assertEquals(0, NightjarPolicyJni.awayAdvice(true, false, true, 0, false, null));
        assertEquals(0, NightjarPolicyJni.awayAdvice(true, false, true, unknown, false, null));
        assertEquals(1, NightjarPolicyJni.awayAdvice(true, true, true, -1, false, null));
        assertEquals(2, NightjarPolicyJni.awayAdvice(true, false, false, 1, true, null));
        assertEquals(3, NightjarPolicyJni.awayAdvice(true, false, true, 1, true,
                "a direct internet path: the PC did not answer in time"));
        assertEquals(4, NightjarPolicyJni.awayAdvice(true, false, true, 1, true,
                "a direct internet path: this device's network blocks UDP to the internet"));
        assertEquals(Away.NONE, NightjarPolicyJni.awayAdvice(true, false, true, 1, true, null));
        assertEquals(Away.NONE, NightjarPolicyJni.awayAdvice(false, false, true, 0, false, null));
    }

    @Test
    public void anOfflinePcSaysWhatToDoInsteadOfTheEnginesWords() {
        Context context = RuntimeEnvironment.getApplication();
        ComputerDetails pc = new ComputerDetails();
        pc.state = ComputerDetails.State.OFFLINE;
        pc.unreachable = "The PC could not be reached. Tried the local network: no answer.";
        pc.awayAdvice = 3;
        assertEquals(context.getString(R.string.away_pc_silent), PcGridAdapter.offlineReason(context, pc, "Offline"));
        assertEquals(R.string.away_pc_silent, Away.adviceText(new ComputerDetails(pc), R.string.pc_offline));

        pc.anotherCertificate = true;
        assertEquals("another PC at its address comes first", context.getString(R.string.pc_another_answers),
                PcGridAdapter.offlineReason(context, pc, "Offline"));

        // Reached again: the advice of the last poll is not shown.
        pc.state = ComputerDetails.State.ONLINE;
        assertEquals(R.string.pc_offline, Away.adviceText(pc, R.string.pc_offline));
        assertEquals(R.string.pc_offline, Away.adviceText(null, R.string.pc_offline));
    }

    /** This machine is on none of these networks, or on none at all: the PC's home then counts as unknown or away. */
    @Test
    public void aCheckAtHomeGoesToTheVpnAddressThePlayerGave() {
        Context context = RuntimeEnvironment.getApplication();
        ComputerDetails pc = new ComputerDetails();
        pc.uuid = "tower";
        pc.activeAddress = new ComputerDetails.AddressTuple("pc.example", 47989);
        assertEquals("no address given", pc.activeAddress, Away.checkedAddress(context, pc));
        pc.manualAddress = new ComputerDetails.AddressTuple("100.101.102.103", 47989);
        pc.ownWay = true;
        assertEquals("not known to be away", pc.manualAddress, Away.checkedAddress(context, pc));
        // An address typed at home that the PC may have left leads nowhere from outside.
        pc.manualAddress = new ComputerDetails.AddressTuple("192.168.50.20", 47989);
        assertEquals(pc.activeAddress, Away.checkedAddress(context, pc));
    }

    @Test
    public void aPcSaysWhichStepIsLeftBeforePlayingAwayFromHome() {
        int unknown = HostCapabilities.UNKNOWN.internetPlayVersion();
        assertEquals(0, NightjarPolicyJni.awayReadiness(false, true, 1, true, false));
        assertEquals(1, NightjarPolicyJni.awayReadiness(false, false, 1, true, false));
        assertEquals(2, NightjarPolicyJni.awayReadiness(false, true, 0, true, false));
        assertEquals(3, NightjarPolicyJni.awayReadiness(false, true, 1, false, false));
        assertEquals(4, NightjarPolicyJni.awayReadiness(false, true, -1, false, false));
        assertEquals(Away.NONE, NightjarPolicyJni.awayReadiness(false, true, unknown, false, false));
        assertEquals(5, NightjarPolicyJni.awayReadiness(false, true, 1, true, true));
        assertEquals("a VPN's address is not the internet by itself", Away.NONE,
                NightjarPolicyJni.awayReadiness(true, true, 1, true, true));
        assertEquals("a VPN leaves no step", Away.NONE, NightjarPolicyJni.awayReadiness(true, true, 0, false, false));

        Context context = RuntimeEnvironment.getApplication();
        ComputerDetails pc = new ComputerDetails();
        pc.internetKey = true;
        assertEquals("not paired: pairing comes first", 0, Away.readinessText(context, pc));
        pc.serverCert = com.limelight.nativeapi.NativeApiFixtures.certificate();
        assertEquals(R.string.away_ready, Away.readinessText(context, pc));
        assertTrue(Away.isReady(context, pc));
        pc.pinnedAddress = new ComputerDetails.AddressTuple("192.168.50.20", 47989);
        assertEquals("only that address is tried, away too", R.string.away_ready_address_chosen, Away.readinessText(context, pc));
        assertFalse(Away.isReady(context, pc));
        assertEquals(0, Away.readinessText(context, null));
    }
}

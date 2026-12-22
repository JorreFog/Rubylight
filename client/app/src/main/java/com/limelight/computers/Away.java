package com.limelight.computers;

import android.content.Context;
import android.preference.PreferenceManager;

import com.limelight.R;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.PairingManager;
import com.limelight.nvstream.jni.NightjarPolicyJni;
import com.limelight.preferences.PreferenceConfiguration;

/**
 * Playing a PC from outside its home network, in the player's words: whether the PC is set up for it, and what to do
 * when it cannot be reached from the network this device is on. nightjar-policy's away.rs decides both, for desktop
 * Nightjar too.
 */
public final class Away {
    /** No advice: at home, or nothing better to say than that the PC is offline. */
    public static final int NONE = -1;
    /** The advice that leads to the Play away from home guide. */
    public static final int SET_UP_AT_HOME = 0;

    private Away() {
    }

    private static boolean onHere(Context context) {
        return PreferenceManager.getDefaultSharedPreferences(context)
                .getBoolean(PreferenceConfiguration.INTERNET_PLAY_PREF_STRING, true);
    }

    /** The advice ({@link ComputerDetails#awayAdvice}) for a PC as last polled. Reads the network interfaces. */
    static int advice(Context context, ComputerDetails computer) {
        // A pinned address is the only one tried, wherever this device is.
        if (computer.state != ComputerDetails.State.OFFLINE || computer.serverCert == null
                || computer.pinnedAddress != null || computer.anotherCertificate) {
            return NONE;
        }
        return NightjarPolicyJni.awayAdvice(AwayWake.isAway(context, computer), computer.ownWay, onHere(context),
                computer.caps.internetPlayVersion(), computer.internetKey, computer.unreachable);
    }

    /**
     * The address a check of playing {@code reached} from elsewhere goes to: the one it answered at, but at home the VPN
     * or public address the player gave it, which its address at home says nothing of. Reads the network interfaces.
     */
    public static ComputerDetails.AddressTuple checkedAddress(Context context, ComputerDetails reached) {
        ComputerDetails.AddressTuple given = reached.manualAddress;
        boolean leadsIn = reached.ownWay && given != null && !AwayWake.isPrivate(given.address);
        return leadsIn && !AwayWake.isAway(context, reached) ? given : reached.activeAddress;
    }

    /** What to do about the unreachable {@code computer}, or {@code otherwise} without advice. */
    public static int adviceText(ComputerDetails computer, int otherwise) {
        if (computer == null || computer.state != ComputerDetails.State.OFFLINE) return otherwise;
        switch (computer.awayAdvice) {
            case SET_UP_AT_HOME: return R.string.away_set_up_at_home;
            case 1: return R.string.away_check_vpn;
            case 2: return R.string.away_turn_on_here;
            case 3: return R.string.away_pc_silent;
            case 4: return R.string.away_network_blocks;
            default: return otherwise;
        }
    }

    /**
     * Whether {@code computer} is set up for playing away from home and the step that is left if not, as a string
     * resource; 0 while nothing is known of it.
     */
    public static int readinessText(Context context, ComputerDetails computer) {
        switch (readiness(context, computer)) {
            case 0: return R.string.away_ready;
            case 1: return R.string.away_ready_turn_on_here;
            case 2: return R.string.away_ready_turn_on_pc;
            case 3: return R.string.away_ready_connect_at_home;
            case 4: return R.string.away_ready_not_offered;
            case 5: return R.string.away_ready_address_chosen;
            default: return 0;
        }
    }

    /** Whether this device reaches {@code computer} from other networks without a VPN. */
    public static boolean isReady(Context context, ComputerDetails computer) {
        return readiness(context, computer) == 0;
    }

    private static int readiness(Context context, ComputerDetails computer) {
        if (computer == null || computer.serverCert == null
                || computer.pairState == PairingManager.PairState.NOT_PAIRED) {
            return NONE;
        }
        return NightjarPolicyJni.awayReadiness(computer.ownWay, onHere(context),
                computer.caps.internetPlayVersion(), computer.internetKey, computer.pinnedAddress != null);
    }
}

package com.limelight.computers;

import android.content.Context;
import android.preference.PreferenceManager;

import com.limelight.R;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.PairingManager;
import com.limelight.nvstream.jni.NightjarPolicyJni;
import com.limelight.nvstream.wol.WakeRelayKeys;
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

    /** What a poll of a PC says about being away: {@link ComputerDetails#fromAway} and {@link ComputerDetails#awayAdvice}. */
    static final class Polled {
        static final Polled NOTHING = new Polled(false, NONE);
        private final boolean fromAway;
        private final int advice;

        private Polled(boolean fromAway, int advice) {
            this.fromAway = fromAway;
            this.advice = advice;
        }

        void noteOn(ComputerDetails computer) {
            computer.fromAway = fromAway;
            computer.awayAdvice = advice;
        }
    }

    /** For a PC just polled. Reads the network interfaces. */
    static Polled polled(Context context, ComputerDetails computer) {
        if (computer.state != ComputerDetails.State.OFFLINE) return Polled.NOTHING;
        boolean away = AwayWake.isAway(context, computer);
        return new Polled(away, advice(context, computer, away));
    }

    private static int advice(Context context, ComputerDetails computer, boolean away) {
        // A pinned address is the only one tried, wherever this device is.
        if (computer.serverCert == null || computer.pinnedAddress != null || computer.anotherCertificate) return NONE;
        return NightjarPolicyJni.awayAdvice(away, computer.ownWay, onHere(context),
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
     * Whether {@code computer} was last seen from another network than its own. There may be no advice there yet: why the
     * way over the internet failed is known only some polls later, and a chosen address gets none at all.
     */
    private static boolean seenFromAway(ComputerDetails computer) {
        return computer != null && computer.state == ComputerDetails.State.OFFLINE && computer.fromAway;
    }

    /** Whether waking {@code computer} from here takes one of its wake relays, which {@link HostActions#wake} asks. */
    public static boolean wakesThroughRelay(Context context, ComputerDetails computer) {
        if (!seenFromAway(computer)) return false;
        WakeRelayKeys.Kept kept = new WakeRelayKeys(context).load(computer.uuid);
        return kept != null && kept.hasRelay();
    }

    /**
     * What to say when {@code computer} is woken from another network: a wake signal from here usually doesn't reach
     * it, and what works. Null at home, while that is not known, and for a PC with a wake relay.
     */
    public static String wakeHint(Context context, ComputerDetails computer) {
        return seenFromAway(computer) ? wakeAdvice(context, computer) : null;
    }

    /**
     * Whether a wake signal from here usually doesn't reach a saved PC nothing has polled, as the widget has it, which
     * asks no relay. Reads the network interfaces.
     */
    public static boolean wakeRarelyArrives(Context context, ComputerDetails computer) {
        return AwayWake.isAway(context, computer);
    }

    private static String wakeAdvice(Context context, ComputerDetails computer) {
        WakeRelayKeys.Kept kept = new WakeRelayKeys(context).load(computer.uuid);
        if (kept == null) return context.getString(R.string.away_wake_unlikely, computer.displayName());
        return kept.hasRelay() ? null : AwayWake.noRelay(computer.displayName()).in(context);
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

package com.limelight.computers;

import android.content.Context;

import androidx.annotation.VisibleForTesting;

import com.limelight.LimeLog;
import com.limelight.console.HostWaker;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.wol.WakeRelayKeys;

import java.io.IOException;
import java.util.concurrent.Executor;

/**
 * Sends a PC's wake packets and, from another network, asks one of its wake relays beside them: for the screens that
 * show the wait for the PC themselves, a game's page, a PC's library and a shortcut. ({@link HostActions} shows the
 * relay's steps in a dialog.) A relay is asked once in a wait, and no longer than that lasts.
 */
public final class RelaySender implements HostWaker.Sender {
    private final HostWaker.Sender packets;
    private final AwayWake.Look look;
    private final AwayWakeFlow.Relay relay;
    private final Executor worker;
    private boolean waiting;
    private boolean asked;
    private long request;

    public RelaySender(Context context, HostWaker.Sender packets) {
        this(packets, computer -> {
            WakeRelayKeys.Kept kept = new WakeRelayKeys(context).load(computer.uuid);
            return new AwayWake.Seen(kept, kept != null && AwayWake.onPcNetwork(context, computer));
        }, AwayWakeFlow.JNI, task -> new Thread(task, "Wake relay").start());
    }

    @VisibleForTesting
    RelaySender(HostWaker.Sender packets, AwayWake.Look look, AwayWakeFlow.Relay relay, Executor worker) {
        this.packets = packets;
        this.look = look;
        this.relay = relay;
        this.worker = worker;
    }

    @Override
    public synchronized void began() {
        waiting = true;
    }

    @Override
    public synchronized void ended() {
        waiting = false;
        if (!asked) return;
        asked = false;
        try {
            relay.cancel(request);
        } catch (LinkageError ignored) {
        }
    }

    @Override
    public void send(ComputerDetails computer) throws IOException {
        boolean relayed = ask(computer);
        try {
            packets.send(computer);
        } catch (IOException e) {
            if (!relayed) throw e;
            // From another network it is the relay that wakes the PC.
            LimeLog.info("Wake: no packet went out to " + computer.uuid + " from away: " + e);
        }
    }

    /** A look that fails leaves the packets. */
    private AwayWake.Seen seen(ComputerDetails computer) {
        try {
            return look.at(computer);
        } catch (RuntimeException e) {
            LimeLog.warning("Wake from away cannot read what it needs for " + computer.uuid + ": " + e);
            return new AwayWake.Seen(null, false);
        }
    }

    /** Whether a relay was asked in this wait, by now. */
    private boolean ask(ComputerDetails computer) {
        AwayWake.Seen seen = seen(computer);
        boolean offline = computer.state == ComputerDetails.State.OFFLINE;
        final long mine;
        synchronized (this) {
            if (asked || !waiting) return asked;
            if (AwayWake.path(offline, seen.onPcNetwork, seen.kept) != AwayWake.Path.RELAY) return false;
            try {
                mine = request = relay.create();
            } catch (LinkageError e) {
                return false;
            }
            asked = true;
        }
        LimeLog.info("Wake: asking a wake relay for " + computer.uuid);
        worker.execute(() -> {
            try {
                String outcome = relay.request(mine, seen.kept.bundle, step -> { });
                LimeLog.info("Wake: the wake relay request for " + computer.uuid + " ended: " + AwayWake.outcomeKey(outcome));
            } catch (LinkageError | RuntimeException e) {
                LimeLog.warning("Wake: the wake relay request failed: " + e);
            }
        });
        return true;
    }
}

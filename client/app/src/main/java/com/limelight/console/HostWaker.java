package com.limelight.console;

import android.content.Context;
import android.os.Handler;

import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.wol.WakeOnLanSender;
import com.limelight.nvstream.wol.WakeTargets;

import java.io.IOException;
import java.util.concurrent.Executor;
import java.util.function.LongSupplier;
import java.util.function.Supplier;

/**
 * Wakes a PC and tells when it answers: it sends the packets the {@link WakeLaunch} plan asks for (off the UI thread)
 * and checks the host the feed reports every {@link #TICK_MS}. All callbacks arrive on the handler's thread. The
 * sender, the clock and the executor are handed in, so a test drives it without a network.
 */
public final class HostWaker {
    public interface Sender {
        void send(ComputerDetails host) throws IOException;

        /** A wait begins, whose packets {@link #send} is asked for. */
        default void began() {
        }

        /** That wait is over: the PC answered, the time ran out, no packet went out or it was cancelled. */
        default void ended() {
        }
    }

    public interface Listener {
        /** The PC answers now. */
        void onOnline();

        /** The PC did not answer within the plan's time. */
        void onTimedOut();

        /** A packet could not be sent at all (no network, no route); the wait ends. */
        void onSendFailed(IOException error);
    }

    static final long TICK_MS = 1_000;

    private final Handler handler;
    private final Executor io;
    private final Sender sender;
    private final Supplier<ComputerDetails> host;
    private final LongSupplier clock;
    private final Listener listener;
    private WakeLaunch plan;
    private int run;

    public HostWaker(Handler handler, Executor io, Sender sender, Supplier<ComputerDetails> host, LongSupplier clock,
              Listener listener) {
        this.handler = handler;
        this.io = io;
        this.sender = sender;
        this.host = host;
        this.clock = clock;
        this.listener = listener;
    }

    /** A PC that is not online, Wake-on-LAN is enabled, and it has a MAC address to wake it by (see {@link WakeTargets#hasMac}). */
    public static boolean canWake(Context context, ComputerDetails host) {
        return host != null && host.state != ComputerDetails.State.ONLINE
                && WakeOnLanSender.isEnabled(context) && WakeTargets.hasMac(context, host);
    }

    public boolean isWaiting() {
        return plan != null;
    }

    /** Starts the wait; false when one is under way already. */
    public boolean start() {
        if (plan != null) {
            return false;
        }
        plan = new WakeLaunch(clock.getAsLong());
        sender.began();
        tick(++run);
        return true;
    }

    public void cancel() {
        clearPlan();
        run++;
    }

    private void clearPlan() {
        if (plan != null) {
            plan.close();
            plan = null;
            sender.ended();
        }
    }

    private void tick(int mine) {
        if (mine != run || plan == null) {
            return;
        }
        ComputerDetails current = host.get();
        boolean online = current != null && current.state == ComputerDetails.State.ONLINE;
        switch (plan.next(online, clock.getAsLong())) {
            case ONLINE:
                clearPlan();
                listener.onOnline();
                return;
            case TIMED_OUT:
                clearPlan();
                listener.onTimedOut();
                return;
            case SEND:
                if (current != null) {
                    send(new ComputerDetails(current), mine);
                }
                break;
            default:
                break;
        }
        handler.postDelayed(() -> tick(mine), TICK_MS);
    }

    private void send(ComputerDetails target, int mine) {
        io.execute(() -> {
            try {
                sender.send(target);
            } catch (IOException e) {
                handler.post(() -> {
                    if (mine == run && plan != null) {
                        clearPlan();
                        listener.onSendFailed(e);
                    }
                });
            }
        });
    }
}

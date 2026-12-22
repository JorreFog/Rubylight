/** The PC and game a menu or confirmation was shown for, checked against the latest poll before dispatch. */
package com.limelight.computers;

import android.app.Activity;
import android.widget.Toast;

import androidx.lifecycle.Lifecycle;
import androidx.lifecycle.LifecycleOwner;

import com.limelight.R;
import com.limelight.computers.ComputerManagerService.ComputerManagerBinder;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.nvstream.http.PairingManager;
import com.limelight.ui.NavigationDialogBuilder;
import com.limelight.utils.ServerHelper;
import com.limelight.utils.UiHelper;

import java.security.cert.X509Certificate;
import java.util.Objects;
import java.util.function.IntConsumer;
import java.util.function.Supplier;

public final class GameAction {
    private final ComputerManagerBinder binder;
    private final String host;
    private final X509Certificate certificate;
    private final int runningId;
    private final String runningUuid;

    public GameAction(ComputerDetails pc, ComputerManagerBinder binder) {
        this.binder = binder;
        host = pc.uuid;
        certificate = pc.serverCert;
        runningId = pc.runningGameId;
        runningUuid = pc.runningGameUuid;
    }

    /** A number alone is not enough on hosts that reuse it. A stable identity also survives a custom title. */
    public static boolean sameApp(NvApp shown, NvApp current) {
        if (shown == null || current == null) return shown == current;
        return shown.getAppId() == current.getAppId() && shown.getControl() == current.getControl()
                && shown.getRole() == current.getRole()
                && shown.getStableId().equalsIgnoreCase(current.getStableId())
                && (shown.getGameId() == null || current.getGameId() == null || shown.getGameId().equals(current.getGameId()))
                && (!shown.getStableId().isEmpty() || Objects.equals(shown.getAppName(), current.getAppName()));
    }

    public boolean sameSession(ComputerDetails pc) {
        return pc != null && runningId == pc.runningGameId
                && Objects.toString(runningUuid, "").equalsIgnoreCase(Objects.toString(pc.runningGameUuid, ""));
    }

    /** Use the new address for the same paired PC. Never carry consent over a service rebind or lost grant. */
    public int problem(ComputerDetails pc, ComputerManagerBinder current, boolean launch) {
        if (current == null || binder != current) return R.string.error_manager_not_running;
        if (pc != null && (host == null || !host.equalsIgnoreCase(pc.uuid)
                || !Objects.equals(certificate, pc.serverCert))) return R.string.scut_not_paired;
        return accessProblem(pc, launch);
    }

    public static int accessProblem(ComputerDetails pc, boolean launch) {
        if (pc == null || pc.state != ComputerDetails.State.ONLINE || pc.activeAddress == null) {
            return R.string.error_pc_offline;
        }
        if (pc.pairState != PairingManager.PairState.PAIRED) return R.string.scut_not_paired;
        if (!pc.hasPermission(ComputerDetails.PERMISSION_VIEW | ComputerDetails.PERMISSION_LAUNCH)) {
            return R.string.startup_permission_denied;
        }
        return launch && !pc.hasPermission(ComputerDetails.PERMISSION_LAUNCH)
                ? R.string.host_launch_permission_denied : 0;
    }

    /** The player still looks at the screen that asked. */
    public static boolean inFront(Activity activity) {
        return !activity.isFinishing() && !activity.isDestroyed() && (!(activity instanceof LifecycleOwner)
                || ((LifecycleOwner) activity).getLifecycle().getCurrentState().isAtLeast(Lifecycle.State.RESUMED));
    }

    public static boolean allowed(Activity activity, int problem) {
        if (!inFront(activity)) return false;
        if (problem == 0) return true;
        say(activity, problem);
        return false;
    }

    /** What the player can do about a missing permission stays until it is read: Android 12 and later cut a toast after two lines. */
    public static void say(Activity activity, int problem) {
        if (problem == R.string.host_launch_permission_denied) {
            UiHelper.showDialog(activity, new NavigationDialogBuilder(activity).setMessage(problem)
                    .setPositiveButton(android.R.string.ok, null).create());
        } else {
            Toast.makeText(activity, problem, Toast.LENGTH_LONG).show();
        }
    }

    /** Resume and Quit in the PC options on both Home and the PCs page. */
    public static IntConsumer pcOptions(Activity activity, Supplier<ComputerDetails> host, Supplier<NvApp> running,
                                        Supplier<ComputerManagerBinder> manager, String source, IntConsumer other) {
        ComputerDetails pc = host.get();
        if (pc == null) return ignored -> allowed(activity, R.string.error_pc_offline);
        GameAction shown = new GameAction(pc, manager.get());
        NvApp known = running.get();
        NvApp game = HostMenu.runningApp(known, pc);
        return action -> {
            if (action != HostMenu.RESUME && action != HostMenu.QUIT) {
                other.accept(action);
                return;
            }
            boolean quit = action == HostMenu.QUIT;
            Runnable dispatch = () -> {
                ComputerDetails current = host.get();
                ComputerManagerBinder binder = manager.get();
                int issue = shown.problem(current, binder, quit);
                if (issue == 0 && (!shown.sameSession(current) || known != null && !sameApp(known, running.get())
                        || !game.matchesRunningApp(current.runningGameId, current.runningGameUuid))) {
                    issue = R.string.library_replace_changed;
                }
                if (!allowed(activity, issue)) return;
                if (quit) ServerHelper.doQuit(activity, current, game, binder, null);
                else ServerHelper.doStart(activity, game, current, binder, source);
            };
            if (quit) UiHelper.displayQuitConfirmationDialog(activity, dispatch, null);
            else dispatch.run();
        };
    }
}

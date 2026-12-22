/** Per-PC Games and Work navigation shared by Home and the PC library. */
package com.limelight.console;

import android.app.Activity;
import android.content.Context;
import android.content.SharedPreferences;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.ScrollView;

import com.limelight.R;
import com.limelight.nativeapi.KnownCapabilities;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.http.PairingManager;
import com.limelight.nvstream.jni.NightjarJni;
import com.limelight.ui.Motion;
import com.limelight.ui.ShellFocus;
import com.limelight.workstation.WorkFilePickerFragment;
import com.limelight.workstation.WorkHostState;
import com.limelight.workstation.WorkSessionController;
import com.limelight.workstation.WorkSubViews;
import com.limelight.workstation.WorkSurfaceHost;
import com.limelight.workstation.WorkToolbar;
import com.limelight.workstation.WorkWindowSwitcher;
import com.limelight.workstation.WorkspaceBinding;

import org.json.JSONException;

import java.util.Objects;
import java.util.function.Supplier;

/** A remembered selection can only choose a page. It never requests a connection or starts a game. */
public final class HomeDestinations {
    /** Real host-backed actions exposed inside the Work destination without inventing backend state. */
    public interface Actions {
        default boolean canOpenDetails(ComputerDetails pc) { return false; }
        default void openDetails(ComputerDetails pc) { }
        default void recheck(ComputerDetails pc) { }
        default boolean canSwitchPc() { return false; }
        default boolean canOpenPcs() { return false; }
        default void openPcs(ComputerDetails pc) { }
    }

    interface BindingFactory {
        WorkspaceBinding create(Activity activity, long handle);
    }

    /** Creates the live Work session controller for the active PC; returning null keeps the unbound guidance. */
    public interface SessionFactory {
        WorkSessionController create(Activity activity, ComputerDetails pc,
                                     WorkSessionController.Host host);

        /** The session of the screen this one replaced goes on here: what follows it moves along. */
        default void moved(WorkSessionController session, ComputerDetails pc) { }
    }

    /** Where a session finds the home screen: the one in front, or none while Android recreates it. */
    static final class SessionHost implements WorkSessionController.Host {
        private HomeDestinations screen;

        SessionHost(HomeDestinations screen) {
            this.screen = screen;
        }

        @Override public void bindWorkState(WorkHostState state) {
            if (screen != null) screen.workView.bindHostState(state);
        }
        @Override public WorkToolbar toolbar() {
            return screen == null ? null : screen.workView.workToolbar();
        }
        @Override public WorkWindowSwitcher windowSwitcher() {
            return screen == null ? null : screen.workView.windowSwitcher();
        }
        @Override public WorkSurfaceHost primarySurfaceHost() {
            return screen == null ? null : screen.workView.primarySurfaceHost();
        }
        @Override public Context context() {
            return screen == null ? null : screen.activity;
        }
    }

    private final Activity activity;
    private final SharedPreferences choices;
    private final Supplier<ComputerDetails> current;
    private final Runnable changed;
    private final Actions actions;
    private final HomeTabBar tabs;
    private final View games, work;
    private final FrameLayout area;
    private final WorkDestinationView workView;
    private final KnownCapabilities.Listener observer;
    private BindingFactory bindingFactory = WorkspaceBinding::new;
    private SessionFactory sessionFactory;
    private WorkSessionController controller;
    private String controllerUuid;
    private SessionHost sessionHost = new SessionHost(this);
    private final KeptWorkSession kept;
    private String uuid;
    private boolean listening;
    private boolean available;
    private boolean showingWork;
    private boolean preferGames;
    private WorkspaceBinding binding;
    private long panelHandle;

    public HomeDestinations(Activity activity, Supplier<ComputerDetails> current, Runnable changed) {
        this(activity, current, changed, new Actions() { });
    }

    public HomeDestinations(Activity activity, Supplier<ComputerDetails> current, Runnable changed, Actions actions) {
        this.activity = activity;
        this.current = current;
        this.changed = changed;
        this.actions = actions == null ? new Actions() { } : actions;
        kept = KeptWorkSession.of(activity);
        // Kept out of settings, sync, saved instance state and the host's data.
        choices = activity.getSharedPreferences("home_destinations", Context.MODE_PRIVATE);
        tabs = activity.findViewById(R.id.home_destinations);
        games = activity.findViewById(R.id.home_games);
        work = activity.findViewById(R.id.home_work);
        area = activity.findViewById(R.id.home_work_area);
        ScrollView status = activity.findViewById(R.id.home_work_status);
        workView = new WorkDestinationView(activity, area, status, new WorkDestinationView.Callbacks() {
            @Override public void onDetails() {
                ComputerDetails pc = activeWorkPc();
                if (pc != null && HomeDestinations.this.actions.canOpenDetails(pc)) {
                    HomeDestinations.this.actions.openDetails(pc);
                }
            }
            @Override public void onRefresh() {
                ComputerDetails pc = activeWorkPc();
                if (pc == null) return;
                refresh();
                if (showingWork && Objects.equals(uuid, pc.uuid)) {
                    HomeDestinations.this.actions.recheck(pc);
                    workView.announceRechecked();
                }
            }
            @Override public void onGames() {
                choose(false);
            }
            @Override public void onPcs() {
                ComputerDetails pc = activeWorkPc();
                if (pc != null && HomeDestinations.this.actions.canOpenPcs()) {
                    HomeDestinations.this.actions.openPcs(pc);
                }
            }
        });
        games.setOnClickListener(v -> choose(false));
        work.setOnClickListener(v -> choose(true));
        observer = id -> activity.runOnUiThread(() -> {
            if (listening && id.equals(uuid)) refresh();
        });
    }

    void setBindingFactory(BindingFactory factory) {
        this.bindingFactory = factory == null ? WorkspaceBinding::new : factory;
    }

    /** Supplies the live Work session controller when the active PC advertises workstation.control.v1. */
    public void setSessionFactory(SessionFactory factory) {
        this.sessionFactory = factory;
    }

    WorkDestinationView workView() {
        return workView;
    }

    WorkSessionController sessionController() {
        return controller;
    }

    public void resume(boolean explicitGames) {
        preferGames = explicitGames;
        listening = true;
        KnownCapabilities.observe(observer);
        kept.screenResumed();
        refresh();
        if (controller != null && showingWork) controller.onResume();
    }

    public void pause() {
        listening = false;
        KnownCapabilities.removeObserver(observer);
        WorkFilePickerFragment picker = WorkFilePickerFragment.find(activity);
        boolean answerDue = picker != null && picker.isPickInFlight() || askingForPermission();
        if (activity.isChangingConfigurations()) {
            if (keepSession()) return;
        } else if (answerDue) {
            kept.hold();
        } else {
            kept.end();
        }
        if (answerDue && controller != null) {
            // Retain the authorized session attachment across the external SAF document picker or
            // Android's permission dialog, while still immediately blanking video and stopping
            // mic/audio/clipboard/polling.
            controller.onPause();
            return;
        }
        if (picker != null) picker.clearPendingOperation();
        clearPanel();
        releaseSessionController();
        if (workView.hostState() != null) workView.bindHostState(null);
    }

    /** Whether Android's question for a permission is in front, also one that the screen before this one asked. */
    private boolean askingForPermission() {
        WorkSubViews subViews = workView.workSubViews();
        return kept.isAnswerDue() || subViews != null && subViews.isAskingForPermission();
    }

    /** Releases every retained Work resource when the host Activity is destroyed. */
    public void destroy() {
        listening = false;
        KnownCapabilities.removeObserver(observer);
        // Recreated while a file picker or permission dialog was in front: that pause was no farewell yet.
        if (activity.isChangingConfigurations()) keepSession();
        clearPanel();
        releaseSessionController();
        if (workView.hostState() != null) workView.bindHostState(null);
    }

    static boolean offered(ComputerDetails pc) {
        if (pc == null || pc.uuid == null || pc.uuid.isEmpty() || pc.caps == null
                || pc.state != ComputerDetails.State.ONLINE || pc.pairState != PairingManager.PairState.PAIRED
                || pc.activeAddress == null || pc.serverCert == null
                || !pc.hasPermission(ComputerDetails.PERMISSION_VIEW)) return false;
        String listing = KnownCapabilities.current(pc.uuid);
        if (listing == null) return false;
        try {
            // Only the paired native listing carries the feature and current View grant.
            // Idle 8.0+ hosts advertise workstation.control.v1 before a session activates
            // workstation.workspaces.v1, so either feature unlocks the Work destination.
            HostCapabilities caps = pc.caps.withNativeCapabilities(listing);
            return caps.has(HostCapabilities.Feature.WORKSTATION_WORKSPACES)
                    || caps.has(HostCapabilities.Feature.WORKSTATION_CONTROL);
        } catch (JSONException invalid) {
            return false;
        }
    }

    static boolean workspacesOffered(ComputerDetails pc) {
        if (pc == null || pc.uuid == null || pc.uuid.isEmpty() || pc.caps == null
                || pc.state != ComputerDetails.State.ONLINE || pc.pairState != PairingManager.PairState.PAIRED
                || pc.activeAddress == null || pc.serverCert == null
                || !pc.hasPermission(ComputerDetails.PERMISSION_VIEW)) return false;
        String listing = KnownCapabilities.current(pc.uuid);
        if (listing == null) return false;
        try {
            return pc.caps.withNativeCapabilities(listing).has(HostCapabilities.Feature.WORKSTATION_WORKSPACES);
        } catch (JSONException invalid) {
            return false;
        }
    }

    /** True when the PC advertises the live Work controller feature; status still gates the view. */
    static boolean controlOffered(ComputerDetails pc) {
        if (pc == null || pc.uuid == null || pc.uuid.isEmpty() || pc.caps == null
                || pc.state != ComputerDetails.State.ONLINE || pc.pairState != PairingManager.PairState.PAIRED
                || pc.activeAddress == null || pc.serverCert == null
                || !pc.hasPermission(ComputerDetails.PERMISSION_VIEW)) return false;
        String listing = KnownCapabilities.current(pc.uuid);
        if (listing == null) return false;
        try {
            return pc.caps.withNativeCapabilities(listing).has(HostCapabilities.Feature.WORKSTATION_CONTROL);
        } catch (JSONException invalid) {
            return false;
        }
    }

    /** True when the PC's current paired capabilities advertise {@code workstation_agent}. */
    static boolean agentOffered(ComputerDetails pc) {
        if (pc == null || pc.uuid == null || pc.uuid.isEmpty() || pc.caps == null
                || pc.state != ComputerDetails.State.ONLINE || pc.pairState != PairingManager.PairState.PAIRED
                || pc.activeAddress == null || pc.serverCert == null
                || !pc.hasPermission(ComputerDetails.PERMISSION_VIEW)) return false;
        String listing = KnownCapabilities.current(pc.uuid);
        if (listing == null) return false;
        try {
            return pc.caps.withNativeCapabilities(listing).hasWorkstationAgent();
        } catch (JSONException invalid) {
            return false;
        }
    }

    static boolean agentControlAllowed(ComputerDetails pc) {
        return pc != null && KnownCapabilities.agentControlAllowed(pc.uuid);
    }

    /** Recheck even for polls that leave all games unchanged. */
    public void refresh() {
        if (!listening) return;
        ComputerDetails pc = current.get();
        String next = pc == null ? null : pc.uuid;
        if (!Objects.equals(uuid, next)) {
            // Both PCs can remember Work. Drop the old page, including its scroll position,
            // before a poll can make the new PC's actions available in the same slot.
            if (area.hasFocus() && !area.isInTouchMode()) work.requestFocus();
            clearPanel();
            if (showingWork) workView.clear();
        }
        uuid = next;
        boolean eligible = offered(pc);
        if (!workspacesOffered(pc)) {
            clearPanel();
        }
        boolean lastWork = eligible && !preferGames && choices.getBoolean(uuid, false);
        display(eligible, NightjarJni.openWorkHome(eligible, lastWork), pc);
        syncSession(pc, false);
    }

    /** Search is a deliberate navigation to Games, including while capabilities are still arriving. */
    public void searchGames() {
        preferGames = true;
        if (available) choose(false);
    }

    private ComputerDetails activeWorkPc() {
        ComputerDetails pc = current.get();
        if (!listening || !available || !showingWork || !offered(pc) || !pc.uuid.equals(uuid)) {
            refresh();
            return null;
        }
        return pc;
    }

    private void choose(boolean selectWork) {
        // A click can have been queued for a PC or a permission that is no longer current.
        ComputerDetails pc = current.get();
        if (!listening || !available || !offered(pc) || !pc.uuid.equals(uuid)) {
            refresh();
            return;
        }
        preferGames = false;
        if (!selectWork) kept.end();
        choices.edit().putBoolean(uuid, selectWork).apply();
        display(true, selectWork, pc);
        syncSession(pc, selectWork);
    }

    /**
     * Keeps the Work session controller aligned with the selected destination and PC. Only an
     * explicit selection or PC change reads status; restoring or polling never starts a session.
     */
    private void syncSession(ComputerDetails pc, boolean force) {
        boolean wanted = listening && showingWork && pc != null && controlOffered(pc)
                && uuid != null && uuid.equals(pc.uuid);
        if (!wanted) {
            if (controller != null && pc != null && Objects.equals(controllerUuid, pc.uuid)
                    && (!agentOffered(pc) || !agentControlAllowed(pc))) {
                controller.setAgentControlAllowed(false);
            }
            releaseSessionController();
            if (workView.hostState() != null) workView.bindHostState(null);
            return;
        }
        if (controller != null && !Objects.equals(controllerUuid, pc.uuid)) {
            releaseSessionController();
        }
        boolean agent = agentOffered(pc);
        if (controller == null) resumeKeptSession(pc);
        if (controller == null) {
            if (sessionFactory != null) {
                try {
                    controller = sessionFactory.create(activity, pc, sessionHost);
                } catch (RuntimeException ignored) {
                    controller = null;
                }
            }
            if (controller == null) {
                workView.bindHostState(null);
                return;
            }
            final String hostUuid = pc.uuid;
            controller.setAgentAuthEpochSupplier(() -> KnownCapabilities.agentAuthEpoch(hostUuid));
            controller.setAgentAuthAllowedSupplier(() -> KnownCapabilities.agentControlAllowed(hostUuid));
            controllerUuid = hostUuid;
            force = true;
        }
        controller.setAgentControlAllowed(agent && agentControlAllowed(pc));
        if (force || !controller.isProjected()) {
            controller.refresh(true, agent);
        } else {
            controller.setWorkstationAgentAdvertised(agent);
        }
    }

    /**
     * Android recreates this screen for a new font, language, dark mode or form. An attached session doesn't end with it:
     * it waits, paused, for the new screen.
     */
    private boolean keepSession() {
        if (controller == null || !controller.state().hasAttachment()) return false;
        boolean askingForPermission = askingForPermission();
        clearPanel();
        if (!controller.isPaused()) controller.onPause();
        controller.bindPrimarySurfaceHost(null);
        kept.keep(new KeptWorkSession.Held(controller, controllerUuid, sessionHost), askingForPermission);
        sessionHost.screen = null;
        controller = null;
        controllerUuid = null;
        workView.bindHostState(null);
        return true;
    }

    /** The other end of {@link #keepSession}: the new screen shows the PC again. */
    private void resumeKeptSession(ComputerDetails pc) {
        KeptWorkSession.Held session = kept.take(pc.uuid);
        if (session == null) return;
        controller = session.controller;
        controllerUuid = pc.uuid;
        sessionHost = session.host;
        sessionHost.screen = this;
        workView.bindHostState(controller.state());
        controller.onHostRecreated();
        if (sessionFactory != null) sessionFactory.moved(controller, pc);
        controller.onResume();
        if (activity.hasWindowFocus()) controller.onFocusGained();
    }

    private void releaseSessionController() {
        if (controller == null) return;
        WorkSessionController released = controller;
        controller = null;
        controllerUuid = null;
        released.release();
    }

    private void display(boolean eligible, boolean selected, ComputerDetails pc) {
        if (eligible == available && showingWork == selected) {
            if (selected && pc != null) {
                if (!workspacesOffered(pc)) clearPanel();
                bindWorkView(pc);
            }
            return;
        }
        boolean switching = available && eligible && showingWork != selected;
        boolean restoreFocus = tabs.hasFocus() || area.hasFocus();
        boolean usingController = !tabs.isInTouchMode();
        available = eligible;
        showingWork = selected;
        // Move off the retiring Work controls before their removal can send focus to the shell.
        if (eligible && !selected && restoreFocus && usingController) games.requestFocus();
        if (!selected) {
            clearPanel();
            workView.clear();
        } else if (pc != null) {
            if (!workspacesOffered(pc)) clearPanel();
            bindWorkView(pc);
        }
        tabs.setVisibility(eligible ? View.VISIBLE : View.GONE);
        games.setSelected(!selected);
        work.setSelected(selected);
        tabs.select(selected, switching);
        area.setVisibility(selected ? View.VISIBLE : View.GONE);
        changed.run();
        if (switching) {
            View content = activity.findViewById(R.id.home_content);
            if (content == null) content = activity.findViewById(R.id.library_content);
            View incoming = selected ? area : content;
            if (incoming != null) Motion.arrive(incoming);
        }
        if (eligible && (selected || restoreFocus) && usingController) {
            (selected ? work : games).requestFocus();
        }
        if (!eligible && restoreFocus) {
            View host = activity.findViewById(R.id.home_pc);
            if (host == null) host = activity.findViewById(R.id.library_options);
            if (host != null && host.isShown()) host.requestFocus();
        }
    }

    private void bindWorkView(ComputerDetails pc) {
        String name = pc.displayName();
        workView.bind(name == null ? "" : name,
                actions.canOpenDetails(pc), actions.canSwitchPc(), actions.canOpenPcs());
    }

    /** Main-thread projection callback for a live native controller. No handle is persisted or read from intents. */
    public void workspaceChanged(String hostUuid, long handle) {
        if (!listening || !showingWork || !Objects.equals(uuid, hostUuid)) return;
        refresh();
        if (!showingWork || !Objects.equals(uuid, hostUuid)) return;
        if (!workspacesOffered(current.get())) {
            clearPanel();
            return;
        }
        if (handle != panelHandle) {
            boolean hadFocus = workView.contentSlot().hasFocus();
            clearPanel();
            if (handle > 0) {
                panelHandle = handle;
                binding = bindingFactory.create(activity, handle);
                binding.setProjectionListener(this::projectionChanged);
                projectionChanged(binding, hadFocus);
            } else if (hadFocus && !tabs.isInTouchMode()) {
                workView.refreshButton().requestFocus();
            }
        } else if (binding != null) {
            binding.refresh();
        }
    }

    /** A synchronous action reply can change the panel even when there is no further native wake. */
    private void projectionChanged(WorkspaceBinding source, boolean hadFocus) {
        ComputerDetails pc = activeWorkPc();
        if (source != binding || pc == null) return;
        if (!workspacesOffered(pc) || source.panel().getVisibility() != View.VISIBLE) clearPanel();
        else workView.attachPanel(source.panel());
        if (hadFocus && !tabs.isInTouchMode() && !workView.contentSlot().hasFocus()) {
            View control = workView.firstContentControl();
            if ((control == null || !control.requestFocus()) && !workView.detailsButton().requestFocus()) {
                work.requestFocus();
            }
        }
    }

    private void clearPanel() {
        if (binding != null) {
            binding.close();
            binding = null;
            panelHandle = 0;
        }
        workView.detachPanel();
    }

    public boolean available() { return available; }
    public boolean showingWork() { return showingWork; }
    public View tabs() { return tabs; }

    /** Keep the selection close to the PC, with enough space for two translated labels. */
    public void place(int left, int top, int right, int bottom) {
        float density = tabs.getResources().getDisplayMetrics().density;
        int max = Math.round(192 * density * Math.max(1f, activity.getResources().getConfiguration().fontScale));
        int width = Math.round(activity.getResources().getConfiguration().screenWidthDp * density);
        tabs.setPaddingRelative(left, 0, Math.max(right, width - left - max), 0);
        ViewGroup.MarginLayoutParams params = (ViewGroup.MarginLayoutParams) tabs.getLayoutParams();
        params.topMargin = params instanceof FrameLayout.LayoutParams ? top : 0;
        tabs.setLayoutParams(params);
        area.setPadding(left, top + params.height, right, bottom);
    }

    /** Forwards runtime permission results (such as Work microphone access) to the active Work sub-views. */
    public boolean onRequestPermissionsResult(int requestCode, String[] permissions,
                                              int[] grantResults) {
        if (requestCode == WorkSubViews.REQUEST_MICROPHONE_PERMISSION) kept.answered();
        WorkSubViews subViews = workView.workSubViews();
        return subViews != null
                && subViews.onRequestPermissionsResult(requestCode, permissions, grantResults);
    }

    public boolean downFromHeader(KeyEvent event, View header) {
        if (!available || event.getAction() != KeyEvent.ACTION_DOWN || event.getKeyCode() != KeyEvent.KEYCODE_DPAD_DOWN) {
            return false;
        }
        if (ShellFocus.downFromTopRow(event, header, showingWork ? work : games)) return true;
        if (!showingWork) return false;
        if (tabs.hasFocus()) return ShellFocus.downFromTopRow(event, tabs, workView.firstFocusable(), area);
        return workView.detailsButton().hasFocus()
                && ShellFocus.downFromTopRow(event, workView.detailsButton(), workView.firstContentControl());
    }
}

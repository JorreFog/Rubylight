/** Per-PC Home navigation, including changes in the active host and its live capabilities. */
package com.limelight.console;

import static com.limelight.nativeapi.NativeApiFixtures.game;
import static com.limelight.nativeapi.NativeApiFixtures.library;
import static com.limelight.nativeapi.NativeApiFixtures.nativeHost;
import static com.limelight.nativeapi.NativeApiFixtures.ok;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;
import static org.robolectric.Shadows.shadowOf;
import static org.robolectric.util.ReflectionHelpers.ClassParameter.from;

import android.Manifest;
import android.app.Application;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.os.Looper;
import android.view.KeyEvent;
import android.view.View;

import com.limelight.AppView;
import com.limelight.AppViewLifecycleTest.Library;
import com.limelight.PcViewLifecycleTest;
import com.limelight.R;
import com.limelight.nativeapi.ConsoleSnapshot;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.KnownCapabilities;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nativeapi.NativeApiException;
import com.limelight.nativeapi.NativeApiTransport;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.PairingManager;
import com.limelight.nvstream.jni.Json;
import com.limelight.workstation.WorkSessionBridge;
import com.limelight.workstation.WorkSessionController;
import com.limelight.workstation.WorkSubViews;
import com.limelight.workstation.WorkspaceBindings;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicLong;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 28, application = Application.class, shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class HomeDestinationsTest extends HomeShellCase {
    @After public void clearHosts() {
        KnownCapabilities.clear();
    }

    static void capabilities(ComputerDetails pc, boolean work, boolean view) throws Exception {
        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        transport.reply(pc.uuid, "capabilities", ok("{\"api_version\":1,"
                + "\"host\":{\"name\":\"Tower\",\"version\":\"8.0.0\",\"unique_id\":\"" + pc.uuid + "\"},"
                + "\"features\":[\"library\""
                + (work ? ",\"workstation.workspaces.v1\"" : "")
                + "],\"permissions\":{\"list\":true,\"view\":" + view + ",\"launch\":true,\"host_control\":true}}"));
        new NativeApiClient(transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto())).capabilities();
    }

    /** Publish the feed and snapshot to the same entry point as a completed Home refresh. */
    private HostFeed show(HomeShellTest.Home screen, ComputerDetails pc) throws Exception {
        HostFeed feed = ReflectionHelpers.getField(screen, "feed");
        ReflectionHelpers.setField(feed, "binder", binder(renamed, removed));
        feed.update(pc);
        ConsoleRig rig = new ConsoleRig(temporary.newFolder());
        try {
            rig.transport.reply(pc.uuid, "library", ok(library("r", game("g", 1, "Orbit", null, false))));
            rig.transport.reply(pc.uuid, "session", ok(NativeApiFixtures.IDLE));
            ConsoleSnapshot snapshot = rig.repository.refresh(Collections.singletonList(pc));
            HomeModel model = HomeModel.of(snapshot, Collections.singleton(pc.uuid));
            int generation = ReflectionHelpers.getField(screen, "generation");
            ReflectionHelpers.callInstanceMethod(screen, "show", from(int.class, generation),
                    from(ConsoleSnapshot.class, snapshot), from(HomeModel.class, model),
                    from(boolean.class, false), from(boolean.class, true));
        } finally {
            rig.close();
        }
        return feed;
    }

    private static void check(HomeShellTest.Home screen, boolean offered, boolean work) {
        assertEquals(offered, screen.findViewById(R.id.home_destinations).isShown());
        assertEquals(work, screen.findViewById(R.id.home_work_area).isShown());
        assertEquals(work, screen.findViewById(R.id.home_work_status).isShown());
        assertEquals(!work, screen.findViewById(R.id.home_content).isShown());
        if (offered) {
            assertEquals(work, screen.findViewById(R.id.home_work).isSelected());
            assertEquals(!work, screen.findViewById(R.id.home_games).isSelected());
        }
        assertNull(shadowOf(screen).getNextStartedActivity());
        assertTrue(screen.woken.isEmpty());
    }

    @Test public void withdrawalHidesWorkEvenWhenTheLibraryAndHostAreUnchanged() throws Exception {
        ComputerDetails pc = nativeHost("tower", "Tower", true);
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            HostFeed feed = show(screen, pc);
            check(screen, false, false);
            capabilities(pc, false, true);
            check(screen, false, false);
            capabilities(pc, true, true);
            assertTrue(HomeDestinations.offered(pc));
            check(screen, true, false);
            View work = screen.findViewById(R.id.home_work);
            work.performClick();
            check(screen, true, true);
            capabilities(pc, true, false);
            work.performClick();
            check(screen, false, false);
            capabilities(pc, true, true);
            check(screen, true, true);
            KnownCapabilities.forget(pc.uuid);
            check(screen, false, false);
            capabilities(pc, true, true);
            pc.state = ComputerDetails.State.OFFLINE;
            feed.update(pc);
            check(screen, false, false);
            pc.state = ComputerDetails.State.ONLINE;
            pc.permission = ComputerDetails.PERMISSION_LAUNCH;
            feed.update(pc);
            check(screen, false, false);
            pc.permission = ComputerDetails.PERMISSION_VIEW;
            pc.pairState = PairingManager.PairState.NOT_PAIRED;
            feed.update(pc);
            check(screen, false, false);
        }
    }

    @Test public void explicitGamesWinsAtStartupWithoutReplacingTheRememberedChoice() throws Exception {
        ComputerDetails pc = nativeHost("tower", "Tower", true);
        ComputerDetails other = nativeHost("desk", "Desk", true);
        capabilities(pc, true, true);
        capabilities(other, true, true);
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            show(screen, pc);
            screen.findViewById(R.id.home_work).performClick();
            check(screen, true, true);
            show(screen, other);
            check(screen, true, false);
        }
        Intent explicit = new Intent(context, HomeShellTest.Home.class).putExtra(ConsoleHomeActivity.EXTRA_OPEN_GAMES, true);
        try (ActivityController<HomeShellTest.Home> controller =
                     Robolectric.buildActivity(HomeShellTest.Home.class, explicit).setup().visible()) {
            show(controller.get(), pc);
            check(controller.get(), true, false);
        }
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            show(screen, pc);
            check(screen, true, true);
            screen.findViewById(R.id.home_search).performClick();
            assertFalse(screen.findViewById(R.id.home_work_area).isShown());
            assertTrue(screen.findViewById(R.id.home_content).isShown());
        }
    }

    @Test public void changingToAnotherWorkPcRetiresTheOldPanelAndIgnoresItsLateWake() throws Exception {
        ComputerDetails pc = nativeHost("studio", "Studio PC", true);
        ComputerDetails other = nativeHost("desk", "Desk PC", true);
        capabilities(pc, true, true);
        capabilities(other, true, true);
        context.getSharedPreferences("home_destinations", Context.MODE_PRIVATE).edit()
                .putBoolean(other.uuid, true).commit();
        AtomicInteger calls = new AtomicInteger();
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            show(screen, pc);
            screen.findViewById(R.id.home_work).performClick();
            HomeDestinations pages = WorkDestinationTest.destinationsOf(screen);
            pages.setBindingFactory((activity, handle) -> WorkspaceBindings.fake(activity, handle, action -> {
                calls.incrementAndGet();
                return WorkDestinationTest.SAVED_WORKSPACE;
            }));
            pages.workspaceChanged(pc.uuid, 41);
            View retired = WorkDestinationTest.panelButton(pages.workView(), R.string.ws_refresh);
            assertTrue(retired.requestFocusFromTouch());
            show(screen, other);
            check(screen, true, true);
            assertEquals(other.name, pages.workView().titleView().getText().toString());
            assertEquals(screen.getString(R.string.ws_no_active_session),
                    pages.workView().sessionStatusView().getText().toString());
            pages.workspaceChanged(pc.uuid, 41);
            retired.performClick();
            assertEquals(1, calls.get());
            pages.workspaceChanged(other.uuid, 42);
            assertEquals(2, calls.get());
            assertFalse(screen.findViewById(R.id.home_work_status).isShown());
            assertNull(nextStarted(screen));
        }
    }

    @Test public void aPcLibraryUsesHomesChoiceAndDropsItOnAFailedRefresh() throws Exception {
        ComputerDetails pc = nativeHost("tower", "Tower", true);
        capabilities(pc, true, true);
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            show(controller.get(), pc);
            controller.get().findViewById(R.id.home_work).performClick();
            check(controller.get(), true, true);
        }
        Intent intent = new Intent(context, Library.class)
                .putExtra(AppView.UUID_EXTRA, pc.uuid).putExtra(AppView.NAME_EXTRA, pc.name);
        try (ActivityController<Library> controller = Robolectric.buildActivity(Library.class, intent).setup().visible()) {
            Library screen = controller.get();
            ReflectionHelpers.setField(screen, "computer", pc);
            ReflectionHelpers.setField(screen, "managerBinder", binder(renamed, removed));
            Object chrome = ReflectionHelpers.getField(screen, "viewChrome");
            ReflectionHelpers.callInstanceMethod(chrome, "updateDestinations");
            assertTrue(screen.findViewById(R.id.home_work_area).isShown());
            assertFalse(screen.findViewById(R.id.library_games_header).isShown());
            NativeApiFixtures.FakeTransport offline = new NativeApiFixtures.FakeTransport();
            offline.unreachable(pc.uuid);
            try {
                new NativeApiClient(offline, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto())).capabilities();
                org.junit.Assert.fail("expected the offline capability read to fail");
            } catch (NativeApiException expected) {
                assertTrue(expected.isUnreachable());
            }
            assertFalse(screen.findViewById(R.id.home_destinations).isShown());
            assertFalse(screen.findViewById(R.id.home_work_area).isShown());
            assertTrue(screen.findViewById(R.id.library_games_header).isShown());
            assertNull(shadowOf(screen).getNextStartedActivity());
        }
    }

    @Test public void aResponseInFlightAtDisconnectCannotRestoreWork() throws Exception {
        ComputerDetails pc = nativeHost("tower", "Tower", true);
        capabilities(pc, true, true);
        String cached = KnownCapabilities.of(pc.uuid);
        assertTrue(HomeDestinations.offered(pc));
        new NativeApiClient((host, op, args) -> {
            KnownCapabilities.disconnected(host.hostUuid);
            return ok(cached);
        }, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto())).capabilities();
        assertEquals(cached, KnownCapabilities.of(pc.uuid));
        assertFalse(HomeDestinations.offered(pc));
        capabilities(pc, true, true);
        assertTrue(HomeDestinations.offered(pc));
    }

    @Test @Config(qualifiers = "w960dp-h540dp-land-television-night-xhdpi")
    public void aControllerCanReachTheSelectedDestinationAndRecoverAfterRevocation() throws Exception {
        ComputerDetails pc = nativeHost("tower", "Tower", true);
        capabilities(pc, true, true);
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            show(screen, pc);
            View header = screen.findViewById(R.id.home_pc);
            assertTrue(header.requestFocus());
            assertTrue(screen.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DPAD_DOWN)));
            assertTrue(screen.findViewById(R.id.home_games).hasFocus());
            View work = screen.findViewById(R.id.home_work);
            assertTrue(work.requestFocus());
            work.performClick();
            check(screen, true, true);
            capabilities(pc, false, true);
            check(screen, false, false);
            assertTrue(header.hasFocus());
        }
    }

    @Test public void controlOnlyIdleHostOffersWorkDestinationWithoutWorkspacesFeature() throws Exception {
        ComputerDetails pc = nativeHost("studio", "Studio PC", true);
        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        transport.reply(pc.uuid, "capabilities", ok("{\"api_version\":1,"
                + "\"host\":{\"name\":\"Studio PC\",\"version\":\"8.0.0\",\"unique_id\":\"" + pc.uuid + "\"},"
                + "\"features\":[\"library\",\"workstation.control.v1\"],"
                + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":true}}"));
        new NativeApiClient(transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto())).capabilities();

        assertTrue(HomeDestinations.offered(pc));
        assertTrue(HomeDestinations.controlOffered(pc));
        assertFalse(HomeDestinations.workspacesOffered(pc));

        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            show(screen, pc);
            check(screen, true, false);
            screen.findViewById(R.id.home_work).performClick();
            assertTrue(screen.findViewById(R.id.home_destinations).isShown());
            assertTrue(screen.findViewById(R.id.home_work_area).isShown());
            assertFalse(screen.findViewById(R.id.home_content).isShown());
            assertTrue(screen.findViewById(R.id.home_work).isSelected());
            assertFalse(screen.findViewById(R.id.home_games).isSelected());

            // Withdrawing view permission hides the Work destination immediately.
            NativeApiFixtures.FakeTransport denied = new NativeApiFixtures.FakeTransport();
            denied.reply(pc.uuid, "capabilities", ok("{\"api_version\":1,"
                    + "\"host\":{\"name\":\"Studio PC\",\"version\":\"8.0.0\",\"unique_id\":\"" + pc.uuid + "\"},"
                    + "\"features\":[\"library\",\"workstation.control.v1\"],"
                    + "\"permissions\":{\"list\":true,\"view\":false,\"launch\":true,\"host_control\":true}}"));
            new NativeApiClient(denied, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto())).capabilities();
            assertFalse(HomeDestinations.offered(pc));
            check(screen, false, false);
        }
    }

    @Test public void withdrawingWorkspacesWhileControlRemainsClearsAttachedWorkspacePanel() throws Exception {
        ComputerDetails pc = nativeHost("studio2", "Studio PC 2", true);
        NativeApiFixtures.FakeTransport both = new NativeApiFixtures.FakeTransport();
        both.reply(pc.uuid, "capabilities", ok("{\"api_version\":1,"
                + "\"host\":{\"name\":\"Studio PC 2\",\"version\":\"8.0.0\",\"unique_id\":\"" + pc.uuid + "\"},"
                + "\"features\":[\"library\",\"workstation.workspaces.v1\",\"workstation.control.v1\"],"
                + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":true}}"));
        new NativeApiClient(both, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto())).capabilities();

        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeShellTest.Home screen = controller.get();
            show(screen, pc);
            screen.findViewById(R.id.home_work).performClick();
            HomeDestinations pages = WorkDestinationTest.destinationsOf(screen);
            AtomicInteger calls = new AtomicInteger();
            pages.setBindingFactory((act, handle) -> WorkspaceBindings.fake(act, handle, action -> {
                calls.incrementAndGet();
                return WorkDestinationTest.SAVED_WORKSPACE;
            }));
            pages.workspaceChanged(pc.uuid, 77L);
            assertTrue(ReflectionHelpers.getField(pages.workView(), "attachedPanel") != null);
            assertEquals(1, calls.get());

            // Withdraw workstation.workspaces.v1 while keeping workstation.control.v1.
            NativeApiFixtures.FakeTransport controlOnly = new NativeApiFixtures.FakeTransport();
            controlOnly.reply(pc.uuid, "capabilities", ok("{\"api_version\":1,"
                    + "\"host\":{\"name\":\"Studio PC 2\",\"version\":\"8.0.0\",\"unique_id\":\"" + pc.uuid + "\"},"
                    + "\"features\":[\"library\",\"workstation.control.v1\"],"
                    + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":true}}"));
            new NativeApiClient(controlOnly, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto())).capabilities();

            // Work tab remains open for control, while the withdrawn WorkspacePanel is immediately cleared.
            assertTrue(screen.findViewById(R.id.home_destinations).isShown());
            assertTrue(screen.findViewById(R.id.home_work_area).isShown());
            assertNull(ReflectionHelpers.getField(pages.workView(), "attachedPanel"));
            assertNull(ReflectionHelpers.getField(pages, "binding"));

            // Subsequent workspaceChanged handle cannot reattach a withdrawn workspace panel.
            pages.workspaceChanged(pc.uuid, 78L);
            assertNull(ReflectionHelpers.getField(pages.workView(), "attachedPanel"));
            assertNull(ReflectionHelpers.getField(pages, "binding"));
            assertEquals(1, calls.get());
        }
    }

    @Test public void agentStatusRemainsVisibleWhenActionGrantsAreWithdrawn() throws Exception {
        ComputerDetails pc = nativeHost("agent-permissions", "Agent PC", true);
        for (boolean launch : new boolean[]{true, false}) {
            for (boolean control : new boolean[]{true, false}) {
                NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
                transport.reply(pc.uuid, "capabilities", ok("{\"api_version\":1,"
                        + "\"host\":{\"name\":\"Agent PC\",\"version\":\"8.0.0\",\"unique_id\":\"" + pc.uuid + "\"},"
                        + "\"features\":[\"workstation.control.v1\",\"workstation_agent\"],"
                        + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":" + launch
                        + ",\"host_control\":" + control + "}}"));
                new NativeApiClient(transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto())).capabilities();
                assertTrue("Read-only agent status remains eligible (launch=" + launch
                        + ", host_control=" + control + ")", HomeDestinations.agentOffered(pc));
                assertEquals("Agent action control requires both launch and host_control (launch="
                                + launch + ", host_control=" + control + ")",
                        launch && control, HomeDestinations.agentControlAllowed(pc));
            }
        }
    }

    @Test public void agentOfferedTracksWorkstationAgentCapabilityAndDisconnect() throws Exception {
        ComputerDetails pc = nativeHost("agent-pc", "Agent PC", true);
        NativeApiFixtures.FakeTransport withoutAgent = new NativeApiFixtures.FakeTransport();
        withoutAgent.reply(pc.uuid, "capabilities", ok("{\"api_version\":1,"
                + "\"host\":{\"name\":\"Agent PC\",\"version\":\"8.0.0\",\"unique_id\":\"" + pc.uuid + "\"},"
                + "\"features\":[\"library\",\"workstation.control.v1\"],"
                + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":true}}"));
        new NativeApiClient(withoutAgent, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto())).capabilities();
        assertFalse(HomeDestinations.agentOffered(pc));

        NativeApiFixtures.FakeTransport withAgent = new NativeApiFixtures.FakeTransport();
        withAgent.reply(pc.uuid, "capabilities", ok("{\"api_version\":1,"
                + "\"host\":{\"name\":\"Agent PC\",\"version\":\"8.0.0\",\"unique_id\":\"" + pc.uuid + "\"},"
                + "\"features\":[\"library\",\"workstation.control.v1\",\"workstation_agent\"],"
                + "\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,\"host_control\":true}}"));
        new NativeApiClient(withAgent, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto())).capabilities();
        assertTrue(HomeDestinations.agentOffered(pc));

        KnownCapabilities.disconnected(pc.uuid);
        assertFalse(HomeDestinations.agentOffered(pc));
    }

    private static void agentCapabilities(ComputerDetails pc, boolean agentFeature,
                                          boolean launch, boolean hostControl) throws Exception {
        NativeApiFixtures.FakeTransport transport = new NativeApiFixtures.FakeTransport();
        transport.reply(pc.uuid, "capabilities", ok("{\"api_version\":1,"
                + "\"host\":{\"name\":\"" + pc.name + "\",\"version\":\"8.0.0\",\"unique_id\":\"" + pc.uuid + "\"},"
                + "\"features\":[\"library\",\"workstation.control.v1\""
                + (agentFeature ? ",\"workstation_agent\"" : "")
                + "],\"permissions\":{\"list\":true,\"view\":true,"
                + "\"launch\":" + launch + ",\"host_control\":" + hostControl + "}}"));
        new NativeApiClient(transport, HostEndpoint.of(pc, "unique", NativeApiFixtures.crypto())).capabilities();
    }

    @Test public void withdrawThenRegrantBeforeUiRefreshSkipsStaleQueuedApproveWhileFreshDispatches()
            throws Exception {
        ComputerDetails pc = nativeHost("agent-race-pc", "Agent Race PC", true);
        agentCapabilities(pc, true, true, true);

        final String statusActive = "{"
                + "\"revision\":7,\"generation\":2,\"phase\":\"active\",\"ready\":true,"
                + "\"caller\":{\"role\":\"control\",\"wan\":false,\"control\":true,\"terminal\":false,"
                + "\"clipboard_read\":false,\"clipboard_write\":false,\"files_read\":false,\"files_write\":false,"
                + "\"notifications\":true,\"approval_required\":false,\"peripherals\":[]},"
                + "\"displays\":1,\"apps\":1}";
        final String agentAwaiting = "{"
                + "\"available\":true,\"state\":\"awaiting_approval\",\"active\":false,\"paused\":false,"
                + "\"awaiting_approval\":true,\"killed\":false,\"pending_request_id\":\"req-1\","
                + "\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"audit_tail\":[]}";
        final String agentActive = "{"
                + "\"available\":true,\"state\":\"active\",\"active\":true,\"paused\":false,"
                + "\"awaiting_approval\":false,\"killed\":false,\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"audit_tail\":[]}";
        final String agentPaused = "{"
                + "\"available\":true,\"state\":\"paused\",\"active\":false,\"paused\":true,"
                + "\"awaiting_approval\":false,\"killed\":false,\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"audit_tail\":[]}";

        final CountDownLatch[] pauseStarted = {new CountDownLatch(1)};
        final CountDownLatch[] allowPauseToFinish = {new CountDownLatch(1)};
        List<String> dispatchedActions = Collections.synchronizedList(new ArrayList<>());

        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(statusActive);
            if ("workstation.agent".equals(op)) return ok(agentAwaiting);
            if ("workstation.agent.action".equals(op)) {
                String action = Json.parseObject(arg).getString("action");
                dispatchedActions.add(action);
                if ("pause".equals(action)) {
                    pauseStarted[0].countDown();
                    try {
                        assertTrue(allowPauseToFinish[0].await(5, TimeUnit.SECONDS));
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                        throw new AssertionError("Pause interrupted unexpectedly", e);
                    }
                    return ok(agentPaused);
                }
                return ok(agentActive);
            }
            throw new AssertionError("unexpected op " + op);
        };

        ExecutorService bgPoller = Executors.newSingleThreadExecutor();
        try (ActivityController<HomeShellTest.Home> activityController = home()) {
            HomeShellTest.Home screen = activityController.get();
            HomeDestinations pages = WorkDestinationTest.destinationsOf(screen);
            pages.setSessionFactory((act, target, host) -> new WorkSessionController(
                    new NativeApiClient(transport, HostEndpoint.of(target, "unique", NativeApiFixtures.crypto())),
                    WorkSessionBridge.UNBOUND, new byte[]{1, 2, 3}, host));
            show(screen, pc);
            screen.findViewById(R.id.home_work).performClick();
            shadowOf(Looper.getMainLooper()).idle();

            WorkSessionController session = pages.sessionController();
            assertNotNull(session);
            assertTrue(session.canControlAgent());
            ExecutorService safetyWorker = ReflectionHelpers.getField(session, "agentSafetyWorker");
            AtomicLong localGen = ReflectionHelpers.getField(session, "agentAuthGeneration");
            long initialLocalGen = localGen.get();

            // Withdraw host_control, launch, and workstation_agent on a background thread and
            // immediately re-grant BEFORE the UI thread pumps either observer notification.
            boolean[][] cases = new boolean[][]{
                    // {agentFeature, launch, hostControl, pumpUiBeforeUnblockingPause}
                    {true, true, false, true},
                    {true, false, true, false},
                    {false, true, true, true},
            };
            for (boolean[] c : cases) {
                dispatchedActions.clear();
                pauseStarted[0] = new CountDownLatch(1);
                allowPauseToFinish[0] = new CountDownLatch(1);
                session.refreshAgentStatus();
                ExecutorService worker = ReflectionHelpers.getField(session, "worker");
                worker.submit(() -> { }).get(5, TimeUnit.SECONDS);
                shadowOf(Looper.getMainLooper()).idle();

                session.requestAgentPause();
                assertTrue("Pause must start executing on agentSafetyWorker",
                        pauseStarted[0].await(5, TimeUnit.SECONDS));
                session.requestAgentApprove();

                bgPoller.submit(() -> {
                    agentCapabilities(pc, c[0], c[1], c[2]);
                    agentCapabilities(pc, true, true, true);
                    return null;
                }).get(5, TimeUnit.SECONDS);

                if (c[3]) {
                    // Pumping both queued UI notifications sees only the re-granted listing and
                    // never increments WorkSessionController's local agentAuthGeneration.
                    shadowOf(Looper.getMainLooper()).idle();
                    assertEquals("UI thread saw only re-granted snapshot", initialLocalGen, localGen.get());
                }

                allowPauseToFinish[0].countDown();
                safetyWorker.submit(() -> { }).get(5, TimeUnit.SECONDS);
                shadowOf(Looper.getMainLooper()).idle();

                assertEquals("Pre-withdrawal Approve must NOT dispatch even after immediate re-grant",
                        List.of("pause"), dispatchedActions);

                // A fresh Approve queued AFTER the re-grant DOES dispatch once awaiting status is current.
                session.refreshAgentStatus();
                worker.submit(() -> { }).get(5, TimeUnit.SECONDS);
                shadowOf(Looper.getMainLooper()).idle();
                session.requestAgentApprove();
                safetyWorker.submit(() -> { }).get(5, TimeUnit.SECONDS);
                shadowOf(Looper.getMainLooper()).idle();
                assertEquals("Fresh Approve queued after re-grant must dispatch",
                        List.of("pause", "approve"), dispatchedActions);
            }
        } finally {
            allowPauseToFinish[0].countDown();
            bgPoller.shutdownNow();
        }
    }

    private static final NativeApiTransport WORKSTATION = workstation("", "");
    private static final NativeApiTransport WORKSTATION_WITH_MICROPHONE =
            workstation("\"microphone\"", "\"capabilities\":{\"microphone\":true},");

    private static NativeApiTransport workstation(String peripherals, String more) {
        return (host, op, arg) -> {
            if ("workstation.status".equals(op)) {
                return ok("{\"revision\":7,\"generation\":2,\"phase\":\"active\",\"ready\":true,"
                        + "\"caller\":{\"role\":\"control\",\"wan\":false,\"control\":true,\"terminal\":false,"
                        + "\"clipboard_read\":false,\"clipboard_write\":false,\"files_read\":false,\"files_write\":false,"
                        + "\"notifications\":true,\"approval_required\":false,\"peripherals\":[" + peripherals + "]},"
                        + more + "\"displays\":1,\"apps\":1}");
            }
            if ("workstation.session".equals(op)) {
                return ok("{\"result\":\"ticket\",\"request_id\":1,\"ticket\":{"
                        + "\"attachment_token\":\"opaque-attachment\",\"generation\":2,\"role\":\"control\","
                        + "\"scope\":\"e3f9c2a1b6d548e0\",\"work_alpn\":\"rubylight-work/1\",\"work_port\":47991}}");
            }
            throw new AssertionError("unexpected op " + op);
        };
    }

    private static HomeDestinations workPages(HomeShellTest.Home screen, List<WorkSessionController> opened) {
        return workPages(screen, opened, WORKSTATION);
    }

    /** The Work pages of this screen; each session they open is added to {@code opened}. */
    private static HomeDestinations workPages(HomeShellTest.Home screen, List<WorkSessionController> opened,
                                              NativeApiTransport workstation) {
        HomeDestinations pages = WorkDestinationTest.destinationsOf(screen);
        pages.setSessionFactory((act, target, host) -> {
            opened.add(new WorkSessionController(
                    new NativeApiClient(workstation, HostEndpoint.of(target, "unique", NativeApiFixtures.crypto())),
                    WorkspaceBindings.sessionBridge(), new byte[]{1, 2, 3}, host, Runnable::run, Runnable::run));
            return opened.get(opened.size() - 1);
        });
        return pages;
    }

    private WorkSessionController attachedSession(HomeShellTest.Home screen, ComputerDetails pc,
                                                  List<WorkSessionController> opened) throws Exception {
        return attachedSession(screen, pc, workPages(screen, opened));
    }

    private WorkSessionController attachedSession(HomeShellTest.Home screen, ComputerDetails pc,
                                                  HomeDestinations pages) throws Exception {
        show(screen, pc);
        screen.findViewById(R.id.home_work).performClick();
        WorkSessionController session = pages.sessionController();
        assertNotNull(session);
        session.start();
        assertTrue(session.isConnected());
        return session;
    }

    /** Android asks in a screen of its own, which pauses Home until the answer. */
    @Test public void askingForTheMicrophoneKeepsTheWorkstationSession() throws Exception {
        String[] asked = {Manifest.permission.RECORD_AUDIO};
        ComputerDetails pc = nativeHost("work-pc", "Work PC", true);
        agentCapabilities(pc, false, true, true);
        for (boolean allowed : new boolean[] {true, false}) {
            shadowOf((Application) context).denyPermissions(asked);
            try (ActivityController<HomeShellTest.Home> controller = home()) {
                HomeDestinations pages = workPages(controller.get(), new ArrayList<>(), WORKSTATION_WITH_MICROPHONE);
                WorkSessionController session = attachedSession(controller.get(), pc, pages);
                HostFeed feed = ReflectionHelpers.getField(controller.get(), "feed");
                ReflectionHelpers.setField(feed, "binder", binder(renamed, removed, pc));
                session.state().setPeripheralClassEnabled("microphone", false);
                WorkSubViews controls = pages.workView().workSubViews();
                controls.selectTab(WorkSubViews.TAB_DEVICES);
                controls.peripheralSwitch("microphone").performClick();
                controller.pause();
                assertTrue("the session waits for the answer", session.isConnected());
                assertTrue(session.isPaused());

                if (allowed) shadowOf((Application) context).grantPermissions(asked);
                controller.get().onRequestPermissionsResult(WorkSubViews.REQUEST_MICROPHONE_PERMISSION, asked,
                        new int[] {allowed ? PackageManager.PERMISSION_GRANTED : PackageManager.PERMISSION_DENIED});
                controller.resume();
                assertSame(session, pages.sessionController());
                assertFalse(session.isPaused());
                assertEquals(allowed, session.state().isPeripheralClassEnabled("microphone"));

                controller.pause();
                assertFalse("leaving Home still ends it", session.isConnected());
                controller.resume();
            }
        }
    }

    /** The phone unfolds under Android's question: the new screen is in front for a moment, then waits under it too. */
    @Test public void aHomeRecreatedUnderTheMicrophoneQuestionKeepsTheWorkstationSession() throws Exception {
        String[] asked = {Manifest.permission.RECORD_AUDIO};
        shadowOf((Application) context).denyPermissions(asked);
        ComputerDetails pc = nativeHost("work-pc", "Work PC", true);
        agentCapabilities(pc, false, true, true);
        List<WorkSessionController> opened = new ArrayList<>();
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            HomeDestinations pages = workPages(controller.get(), opened, WORKSTATION_WITH_MICROPHONE);
            WorkSessionController session = attachedSession(controller.get(), pc, pages);
            session.state().setPeripheralClassEnabled("microphone", false);
            WorkSubViews controls = pages.workView().workSubViews();
            controls.selectTab(WorkSubViews.TAB_DEVICES);
            controls.peripheralSwitch("microphone").performClick();
            controller.pause();
            controller.recreate();
            controller.pause();
            assertTrue("the session waits for the answer", session.isConnected());

            controller.get().onRequestPermissionsResult(WorkSubViews.REQUEST_MICROPHONE_PERMISSION, asked,
                    new int[] {PackageManager.PERMISSION_DENIED});
            controller.resume();
            pages = workPages(controller.get(), opened, WORKSTATION_WITH_MICROPHONE);
            show(controller.get(), pc);
            assertSame(session, pages.sessionController());
            assertFalse(session.isPaused());

            controller.pause();
            assertFalse("leaving Home still ends it", session.isConnected());
            controller.resume();
        }
    }

    /** Dark mode, another font or language and a phone that unfolds recreate Home. */
    @Test public void aWorkstationSessionGoesOnOverARecreatedHome() throws Exception {
        ComputerDetails pc = nativeHost("work-pc", "Work PC", true);
        agentCapabilities(pc, false, true, true);
        List<WorkSessionController> opened = new ArrayList<>();
        try (ActivityController<HomeShellTest.Home> controller = home()) {
            WorkSessionController session = attachedSession(controller.get(), pc, opened);
            controller.recreate();
            assertTrue("it waits for the new screen", session.isConnected());
            assertTrue("and shows, plays and records nothing meanwhile", session.isPaused());

            HomeDestinations pages = workPages(controller.get(), opened);
            show(controller.get(), pc);
            assertSame(session, pages.sessionController());
            assertEquals("no second one was opened", 1, opened.size());
            assertTrue(session.isConnected());
            assertFalse(session.isPaused());
            assertSame(session.state(), pages.workView().hostState());

            controller.pause();
            assertFalse("leaving Home still ends it", session.isConnected());
            controller.resume();
        }
    }

    @Test public void aKeptWorkstationSessionEndsWhenNoScreenComesForIt() throws Exception {
        ComputerDetails pc = nativeHost("work-pc", "Work PC", true);
        ComputerDetails other = nativeHost("other-pc", "Other PC", true);
        agentCapabilities(pc, false, true, true);
        agentCapabilities(other, false, true, true);
        context.getSharedPreferences("home_destinations", Context.MODE_PRIVATE).edit()
                .putBoolean(other.uuid, true).commit();
        for (String end : new String[] {"the PC stays away", "another PC's Work", "Home left"}) {
            List<WorkSessionController> opened = new ArrayList<>();
            try (ActivityController<HomeShellTest.Home> controller = home()) {
                WorkSessionController session = attachedSession(controller.get(), pc, opened);
                controller.recreate();
                assertTrue(end, session.isConnected());
                if (end.equals("the PC stays away")) {
                    shadowOf(Looper.getMainLooper()).idleFor(KeptWorkSession.WAIT_MS + 1, TimeUnit.MILLISECONDS);
                } else if (end.equals("another PC's Work")) {
                    HomeDestinations pages = workPages(controller.get(), opened);
                    show(controller.get(), other);
                    assertSame(opened.get(1), pages.sessionController());
                } else {
                    controller.pause();
                }
                assertFalse(end, session.isConnected());
                if (end.equals("Home left")) controller.resume();
            }
        }
    }

    @Test public void acceptedEmergencyTakeoverCompletesAcrossOrdinaryHomeDestinationsTeardown()
            throws Exception {
        ComputerDetails pc = nativeHost("agent-takeover-pc", "Agent Takeover PC", true);
        agentCapabilities(pc, true, true, true);

        final String statusActive = "{"
                + "\"revision\":7,\"generation\":2,\"phase\":\"active\",\"ready\":true,"
                + "\"caller\":{\"role\":\"control\",\"wan\":false,\"control\":true,\"terminal\":false,"
                + "\"clipboard_read\":false,\"clipboard_write\":false,\"files_read\":false,\"files_write\":false,"
                + "\"notifications\":true,\"approval_required\":false,\"peripherals\":[]},"
                + "\"displays\":1,\"apps\":1}";
        final String agentActive = "{"
                + "\"available\":true,\"state\":\"active\",\"active\":true,\"paused\":false,"
                + "\"awaiting_approval\":false,\"killed\":false,\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"audit_tail\":[]}";
        final String agentKilled = "{"
                + "\"available\":true,\"state\":\"killed\",\"active\":false,\"paused\":false,"
                + "\"awaiting_approval\":false,\"killed\":true,\"panic_hotkey\":\"Ctrl+Alt+Esc\",\"audit_tail\":[]}";

        CountDownLatch takeoverStarted = new CountDownLatch(1);
        CountDownLatch allowTakeoverToFinish = new CountDownLatch(1);
        CountDownLatch takeoverCompleted = new CountDownLatch(1);
        List<String> dispatchedActions = Collections.synchronizedList(new ArrayList<>());

        NativeApiTransport transport = (host, op, arg) -> {
            if ("workstation.status".equals(op)) return ok(statusActive);
            if ("workstation.agent".equals(op)) return ok(agentActive);
            if ("workstation.agent.action".equals(op)) {
                String action = Json.parseObject(arg).getString("action");
                dispatchedActions.add(action);
                takeoverStarted.countDown();
                try {
                    assertTrue(allowTakeoverToFinish.await(5, TimeUnit.SECONDS));
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    throw new AssertionError("Emergency takeover must not be interrupted by teardown", e);
                }
                takeoverCompleted.countDown();
                return ok(agentKilled);
            }
            throw new AssertionError("unexpected op " + op);
        };

        try (ActivityController<HomeShellTest.Home> activityController = home()) {
            HomeShellTest.Home screen = activityController.get();
            HomeDestinations pages = WorkDestinationTest.destinationsOf(screen);
            pages.setSessionFactory((act, target, host) -> new WorkSessionController(
                    new NativeApiClient(transport, HostEndpoint.of(target, "unique", NativeApiFixtures.crypto())),
                    WorkSessionBridge.UNBOUND, new byte[]{1, 2, 3}, host));
            show(screen, pc);
            screen.findViewById(R.id.home_work).performClick();
            shadowOf(Looper.getMainLooper()).idle();

            WorkSessionController session = pages.sessionController();
            assertNotNull(session);
            ExecutorService takeoverWorker = ReflectionHelpers.getField(session, "agentTakeoverWorker");

            session.requestAgentTakeOver();
            assertTrue("Takeover must start on dedicated takeover lane",
                    takeoverStarted.await(5, TimeUnit.SECONDS));

            // Ordinary controller teardown (switching back to Games) while permissions are still granted.
            screen.findViewById(R.id.home_games).performClick();
            shadowOf(Looper.getMainLooper()).idle();
            assertNull("Switching to Games must release the active session controller",
                    pages.sessionController());

            allowTakeoverToFinish.countDown();
            assertTrue("Accepted emergency TAKEOVER must complete across ordinary teardown",
                    takeoverCompleted.await(5, TimeUnit.SECONDS));
            assertEquals(List.of("takeover"), dispatchedActions);
            assertTrue(takeoverWorker.awaitTermination(5, TimeUnit.SECONDS));
        } finally {
            allowTakeoverToFinish.countDown();
        }
    }
}

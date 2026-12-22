package com.limelight.console;

import static com.limelight.nativeapi.NativeApiFixtures.game;
import static com.limelight.nativeapi.NativeApiFixtures.library;
import static com.limelight.nativeapi.NativeApiFixtures.nativeHost;
import static com.limelight.nativeapi.NativeApiFixtures.ok;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;
import static org.robolectric.Shadows.shadowOf;

import android.app.Application;
import android.content.Context;
import android.content.Intent;
import android.view.View;
import android.content.ServiceConnection;
import android.os.Build;
import android.os.Looper;
import android.preference.PreferenceManager;
import android.widget.TextView;

import com.limelight.PcViewLifecycleTest;
import com.limelight.R;
import com.limelight.computers.ComputerManagerListener;
import com.limelight.computers.ComputerManagerService;
import com.limelight.nativeapi.ConsoleRepository;
import com.limelight.nativeapi.NativeApiFixtures;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.preferences.AppQuitOnLeave;
import com.limelight.preferences.AppStreamSettings;
import com.limelight.preferences.GlPreferences;
import com.limelight.preferences.PreferenceConfiguration;

import org.junit.After;
import org.junit.Before;
import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.io.File;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;

/** Play on a game's page when its PC is away: it says Wake PC and play, and pressing it sends the wake packet. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 28, application = Application.class, shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class GameDetailWakeTest {
    @Rule public TemporaryFolder temporary = new TemporaryFolder();

    /** The page without the computer manager service, with the test's library and a wake sender that stays off the network. */
    public static class Detail extends GameDetailActivity {
        static ConsoleRepository repository;
        static final List<String> woken = Collections.synchronizedList(new ArrayList<>());
        static final List<String> played = Collections.synchronizedList(new ArrayList<>());
        /** This page's own starts: a page another test left behind can still add to {@link #played}. */
        final List<String> plays = Collections.synchronizedList(new ArrayList<>());
        final List<String> quits = new ArrayList<>();

        @Override public boolean bindService(Intent intent, ServiceConnection connection, int flags) {
            return false;
        }

        @Override protected ConsoleRepository createRepository(String uniqueId) {
            return repository;
        }

        @Override protected void sendWake(ComputerDetails computer) {
            woken.add(computer.uuid);
        }

        @Override protected void play(NvApp app, ComputerDetails computer) {
            played.add(app.getAppName());
            plays.add(app.getAppName());
        }

        @Override protected void end(NvApp app, ComputerDetails computer, Runnable onComplete) {
            quits.add(app.getAppName());
        }
    }

    private Context context;

    @Before
    public void setUp() throws Exception {
        context = RuntimeEnvironment.getApplication();
        PreferenceManager.getDefaultSharedPreferences(context).edit().clear().commit();
        GlPreferences gl = GlPreferences.readPreferences(context);
        gl.savedFingerprint = Build.FINGERPRINT;
        gl.glRenderer = "Test renderer";
        gl.writePreferences();
        File directory = new File(context.getFilesDir(), "console-library");
        assertTrue(directory.isDirectory() || directory.mkdirs());
        Detail.woken.clear();
        Detail.played.clear();
    }

    @After
    public void tearDown() {
        Detail.repository = null;
        PreferenceManager.getDefaultSharedPreferences(context).edit().clear().commit();
    }

    private final List<String> polls = Collections.synchronizedList(new ArrayList<>());
    private ComputerDetails answer;

    private ComputerManagerService.ComputerManagerBinder binder() {
        return new ComputerManagerService().new ComputerManagerBinder() {
            @Override public boolean isPersistent() { return false; }
            @Override public void startPolling(ComputerManagerListener listener) { }
            @Override public void stopPolling() { }
            @Override public void renameComputer(String uuid, String alias) { }
            @Override public void removeComputer(ComputerDetails computer) { }
            @Override public void invalidateStateForComputer(String uuid) { }
            @Override public ComputerDetails pollComputerNow(String uuid) {
                polls.add(uuid);
                return answer != null ? answer : nativeHost(uuid, "Tower", false);
            }
            @Override public String getUniqueId() { return "unique"; }
            @Override public void waitForPollingStopped() { }
        };
    }

    private static void await(BooleanSupplier done) throws Exception {
        long end = System.currentTimeMillis() + 5000;
        while (!done.getAsBoolean() && System.currentTimeMillis() < end) {
            shadowOf(Looper.getMainLooper()).idleFor(50, java.util.concurrent.TimeUnit.MILLISECONDS);
            Thread.sleep(5);
        }
        assertTrue("in time", done.getAsBoolean());
    }

    /** The page of Portal on Tower, opened while Tower is away (with a MAC address, unless {@code mac} is null). */
    private final class Page {
        final ConsoleRig rig;
        final ActivityController<Detail> controller;
        final Detail screen;
        final HostFeed feed;
        final TextView play;
        final TextView note;

        Page(String mac) throws Exception {
            this(mac, false, false);
        }

        /** {@code pressedOnHome}: opened by Wake up on Home; {@code answers}: Tower came back by itself meanwhile. */
        Page(String mac, boolean pressedOnHome, boolean answers) throws Exception {
            rig = new ConsoleRig(temporary.newFolder());
            // The PC listed its games once while it was awake; now only that is left of it.
            rig.transport.reply("tower", "library", ok(library("r", game("t-portal", 11, "Portal", "steam:400", false))));
            rig.transport.reply("tower", "session", ok(NativeApiFixtures.IDLE));
            rig.repository.refresh(Collections.singletonList(nativeHost("tower", "Tower", true)));
            Detail.repository = rig.repository;

            Intent intent = new Intent(context, Detail.class)
                    .putExtra(GameDetailActivity.EXTRA_HOST_UUID, "tower")
                    .putExtra(GameDetailActivity.EXTRA_APP_ID, 11)
                    .putExtra(GameDetailActivity.EXTRA_TITLE, "Portal")
                    .putExtra(GameDetailActivity.EXTRA_HOST_NAME, "Tower")
                    .putExtra(GameDetailActivity.EXTRA_WAKE_PLAY, pressedOnHome);
            controller = Robolectric.buildActivity(Detail.class, intent).setup().visible();
            screen = controller.get();
            feed = ReflectionHelpers.getField(screen, "feed");
            ReflectionHelpers.setField(feed, "binder", binder());
            host(answers, mac);
            play = screen.findViewById(R.id.detail_play);
            note = screen.findViewById(R.id.detail_note);
        }

        /** Tower as the feed reports it now. */
        void host(boolean online, String mac) {
            ComputerDetails tower = nativeHost("tower", "Tower", online);
            tower.macAddress = mac;
            feed.update(tower);
        }

        /** Another device plays Portal, or else Zelda. */
        void otherDeviceRuns(boolean portal) {
            rig.transport.reply("tower", "library", ok(library(portal ? "p" : "z",
                    game("t-portal", 11, "Portal", "steam:400", portal), game("t-zelda", 12, "Zelda", null, !portal))));
            rig.transport.reply("tower", "session", ok(NativeApiFixtures.session("streaming", "other_device", "null", "[]")));
        }

        /** Presses Quit game in the question; the PC answers the read that follows once the latch opens. */
        java.util.concurrent.CountDownLatch confirmQuit(androidx.appcompat.app.AlertDialog dialog) {
            java.util.concurrent.CountDownLatch pcAnswers = new java.util.concurrent.CountDownLatch(1);
            ReflectionHelpers.<java.util.concurrent.ExecutorService>getField(screen, "worker")
                    .submit(() -> pcAnswers.await(5, TimeUnit.SECONDS));
            dialog.getButton(androidx.appcompat.app.AlertDialog.BUTTON_POSITIVE).performClick();
            // The click is only posted: the read is queued once the main looper ran.
            pass(1);
            assertEquals(screen.getString(R.string.applist_quit_app) + " Portal...",
                    org.robolectric.shadows.ShadowToast.getTextOfLatestToast());
            return pcAnswers;
        }

        /** The time passes on the main looper, as the waker's one-second ticks need. */
        void pass(long ms) {
            shadowOf(Looper.getMainLooper()).idleFor(ms, TimeUnit.MILLISECONDS);
        }

        void readsDone() throws Exception {
            ReflectionHelpers.<java.util.concurrent.ExecutorService>getField(screen, "worker")
                    .submit(() -> { }).get(5, TimeUnit.SECONDS);
            pass(20);
        }

        void waitForWakeButton() throws Exception {
            String wake = screen.getString(R.string.console_wake_and_play);
            await(() -> play.getText().toString().equals(wake) && play.isEnabled());
        }

        void close() {
            controller.pause().stop().destroy();
            rig.close();
        }
    }

    @Test
    public void playOnAPcThatIsAwayWakesItAndStartsTheGameOnceWhenItAnswers() throws Exception {
        Page page = new Page("aa:bb:cc:dd:ee:ff");
        try {
            page.waitForWakeButton();
            assertTrue(Detail.woken.isEmpty());

            page.play.performClick();
            await(() -> Detail.woken.size() == 1);
            assertEquals("tower", Detail.woken.get(0));
            assertEquals("the button says it is waiting", page.screen.getString(R.string.wol_waking_pc),
                    page.play.getText().toString());
            assertEquals(page.screen.getString(R.string.console_wake_waiting, "Tower"), page.note.getText().toString());
            assertTrue("nothing starts while it sleeps", Detail.played.isEmpty());

            page.host(true, "aa:bb:cc:dd:ee:ff");
            page.pass(1_100);
            await(() -> Detail.played.size() == 1);
            assertEquals("Portal", Detail.played.get(0));
            page.pass(60_000);
            page.readsDone();
            page.pass(1_000);
            assertEquals("exactly one start", 1, Detail.played.size());
        } finally {
            page.close();
        }
    }

    @Test
    public void wakeUpPressedOnHomeWakesAtOnceAndStartsTheGameOnce() throws Exception {
        Page page = new Page("aa:bb:cc:dd:ee:ff", true, false);
        try {
            await(() -> Detail.woken.size() == 1);
            assertEquals(page.screen.getString(R.string.wol_waking_pc), page.play.getText().toString());
            assertTrue("nothing starts while it sleeps", Detail.played.isEmpty());
            page.host(true, "aa:bb:cc:dd:ee:ff");
            page.pass(1_100);
            await(() -> Detail.played.size() == 1);

            // Back from the game, with the PC asleep again: the press on Home was for that one time.
            page.controller.pause();
            page.host(false, "aa:bb:cc:dd:ee:ff");
            page.controller.resume();
            page.waitForWakeButton();
            page.pass(5_000);
            page.readsDone();
            assertEquals(1, Detail.woken.size());
            assertEquals(1, Detail.played.size());
        } finally {
            page.close();
        }
    }

    @Test
    public void wakeUpPressedOnHomeStartsNothingOnAPcThatAnswersAlreadyOrCannotBeWoken() throws Exception {
        for (boolean answers : new boolean[] {true, false}) {
            Page page = new Page(answers ? "aa:bb:cc:dd:ee:ff" : null, true, answers);
            try {
                String label = page.screen.getString(answers ? R.string.library_play : R.string.files_refresh);
                await(() -> page.play.getText().toString().equals(label) && page.play.isEnabled());
                page.pass(5_000);
                page.readsDone();
                assertTrue(Detail.woken.isEmpty());
                assertTrue(page.screen.plays.isEmpty());
            } finally {
                page.close();
            }
        }
    }

    @Test
    public void quitFromTheDetailPageDoesNotEndANewSessionAfterThePcReturns() throws Exception {
        Page page = new Page("aa:bb:cc:dd:ee:ff");
        try {
            page.waitForWakeButton();
            page.rig.transport.reply("tower", "session", ok(NativeApiFixtures.session("streaming", "you",
                    "{\"install_id\":\"t-portal\",\"app_id\":11,\"title\":\"Portal\"}", "[]")));
            ComputerDetails host = nativeHost("tower", "Tower", true);
            host.runningGameId = 11;
            page.feed.update(host);
            View quit = page.screen.findViewById(R.id.detail_end);
            await(quit::isShown);
            assertTrue(quit.performClick());
            androidx.appcompat.app.AlertDialog dialog =
                    (androidx.appcompat.app.AlertDialog) org.robolectric.shadows.ShadowDialog.getLatestDialog();
            ComputerDetails next = new ComputerDetails(host);
            next.runningGameId = 12;
            page.feed.update(next);
            dialog.getButton(androidx.appcompat.app.AlertDialog.BUTTON_POSITIVE).performClick();
            page.pass(10);
            assertTrue(page.screen.quits.isEmpty());
            assertEquals(page.screen.getString(R.string.library_replace_changed),
                    org.robolectric.shadows.ShadowToast.getTextOfLatestToast());
        } finally {
            page.close();
        }
    }

    /** As 8.0.1 left them, under the numeric ID alone: opening the page is enough for a start from the PC's list. */
    @Test
    public void openingThePageMovesItsOwnValuesToTheUuidWithAndWithoutThePcsList() throws Exception {
        for (String listed : new String[] {null, "T-PORTAL"}) {
            String uuid = listed == null ? "t-portal" : listed;
            for (String store : new String[] {"AppStreamSettings", "AppQuitOnLeave"}) {
                context.getSharedPreferences(store, Context.MODE_PRIVATE).edit().clear().commit();
            }
            context.getSharedPreferences("AppStreamSettings", Context.MODE_PRIVATE).edit()
                    .putString("tower/id:11", "v2;refresh=12000").commit();
            AppQuitOnLeave.setEnabled(context, "tower", null, 11, true);
            if (listed != null) {
                try (java.io.OutputStream out = com.limelight.utils.CacheHelper.openCacheFileForOutput(
                        context.getCacheDir(), "applist", "tower")) {
                    out.write(("<root status_code=\"200\"><App><AppTitle>Portal</AppTitle><ID>11</ID><UUID>" + listed
                            + "</UUID></App></root>").getBytes(java.nio.charset.StandardCharsets.UTF_8));
                }
            }
            Page page = new Page("aa:bb:cc:dd:ee:ff");
            try {
                await(() -> page.screen.listedUuid.equals(uuid));
                assertEquals(Integer.valueOf(12000),
                        AppStreamSettings.load(context, "tower", uuid, 11).refreshRateX100);
                assertTrue(AppQuitOnLeave.isEnabled(context, "tower", uuid, 11));
                assertTrue(page.screen.findViewById(R.id.detail_profile).performClick());
                assertEquals(uuid, shadowOf(page.screen).getNextStartedActivity().getStringExtra("app_stable_id"));
            } finally {
                page.close();
                com.limelight.utils.CacheHelper.deleteCacheFile(context.getCacheDir(), "applist", "tower");
                for (String store : new String[] {"AppStreamSettings", "AppQuitOnLeave"}) {
                    context.getSharedPreferences(store, Context.MODE_PRIVATE).edit().clear().commit();
                }
            }
        }
    }

    /** The PC names its running game only to the device it belongs to, so for this one its reports stay the same. */
    @Test
    public void quitEndsAnotherDevicesGameOnlyWhileThePcStillRunsIt() throws Exception {
        for (boolean changes : new boolean[] {false, true}) {
            Page page = new Page("aa:bb:cc:dd:ee:ff");
            try {
                page.waitForWakeButton();
                page.otherDeviceRuns(true);
                page.host(true, "aa:bb:cc:dd:ee:ff");
                View quit = page.screen.findViewById(R.id.detail_end);
                await(quit::isShown);
                page.readsDone();
                assertTrue(quit.performClick());
                androidx.appcompat.app.AlertDialog dialog =
                        (androidx.appcompat.app.AlertDialog) org.robolectric.shadows.ShadowDialog.getLatestDialog();
                assertEquals(page.screen.getString(R.string.applist_quit_other_device_confirm),
                        String.valueOf(dialog.<TextView>findViewById(android.R.id.message).getText()));
                if (changes) page.otherDeviceRuns(false);
                java.util.concurrent.CountDownLatch pcAnswers = page.confirmQuit(dialog);
                assertTrue("nothing is quit before the PC answered", page.screen.quits.isEmpty());
                pcAnswers.countDown();
                page.readsDone();
                if (changes) {
                    assertTrue("Zelda runs now", page.screen.quits.isEmpty());
                    assertEquals(page.screen.getString(R.string.library_replace_changed),
                            org.robolectric.shadows.ShadowToast.getTextOfLatestToast());
                } else {
                    assertEquals(Collections.singletonList("Portal"), page.screen.quits);
                }
            } finally {
                page.close();
            }
        }
    }

    /** A friend with an invite may join the game that is played, start none and quit none. */
    @Test
    public void aFriendWithAnInviteJoinsTheGameThatIsPlayedAndIsOfferedNoQuit() throws Exception {
        for (boolean played : new boolean[] {true, false}) {
            Page page = new Page("aa:bb:cc:dd:ee:ff");
            try {
                page.waitForWakeButton();
                page.otherDeviceRuns(played);
                ComputerDetails tower = nativeHost("tower", "Tower", true);
                tower.permission = ComputerDetails.PERMISSION_LIST | ComputerDetails.PERMISSION_VIEW;
                page.feed.update(tower);
                String play = page.screen.getString(R.string.library_play);
                await(() -> page.play.getText().toString().equals(play) && page.play.isEnabled());
                await(() -> page.screen.model.runsForOtherDevice == played && page.screen.model.playingElsewhere);
                page.readsDone();
                assertFalse(page.screen.findViewById(R.id.detail_end).isShown());
                assertTrue(page.play.performClick());
                page.pass(1);
                assertEquals(played ? Collections.singletonList("Portal") : Collections.emptyList(), page.screen.plays);
            } finally {
                page.close();
            }
        }
    }

    @Test
    public void closingThePageBeforeThePcAnsweredSaysThatNothingWasQuit() throws Exception {
        Page page = new Page("aa:bb:cc:dd:ee:ff");
        page.waitForWakeButton();
        page.otherDeviceRuns(true);
        page.host(true, "aa:bb:cc:dd:ee:ff");
        View quit = page.screen.findViewById(R.id.detail_end);
        await(quit::isShown);
        page.readsDone();
        assertTrue(quit.performClick());
        page.confirmQuit((androidx.appcompat.app.AlertDialog) org.robolectric.shadows.ShadowDialog.getLatestDialog());
        String notQuit = page.screen.getString(R.string.applist_quit_screen_left, "Portal");
        page.close();
        shadowOf(Looper.getMainLooper()).idle();
        assertTrue(page.screen.quits.isEmpty());
        assertEquals(notQuit, org.robolectric.shadows.ShadowToast.getTextOfLatestToast());
    }

    @Test
    public void wakeAndPlayCannotLaunchAReplacementUnderTheSameNameAndNumber() throws Exception {
        Page page = new Page("aa:bb:cc:dd:ee:ff");
        try {
            page.waitForWakeButton();
            page.play.performClick();
            await(() -> Detail.woken.size() == 1);
            page.rig.transport.reply("tower", "library", ok(library("r2", game("different-install", 11,
                    "Portal", "steam:400", false))));
            page.host(true, "aa:bb:cc:dd:ee:ff");
            page.pass(1_100);
            // The refreshed model can arrive before the waker's next tick handles the pending start.
            await(() -> {
                android.app.Dialog dialog = org.robolectric.shadows.ShadowDialog.getLatestDialog();
                return dialog != null && dialog.isShowing();
            });
            assertEquals("different-install", page.screen.model.source.stableId());
            assertTrue(page.screen.plays.isEmpty());
            androidx.appcompat.app.AlertDialog dialog =
                    (androidx.appcompat.app.AlertDialog) org.robolectric.shadows.ShadowDialog.getLatestDialog();
            assertEquals(page.screen.getString(R.string.startup_app_missing),
                    ((TextView) dialog.findViewById(android.R.id.message)).getText().toString());
        } finally {
            page.close();
        }
    }

    @Test
    public void theFirstDpadPressAfterATouchLandsOnWakeAndPlayNotOnBack() throws Exception {
        Page page = new Page("aa:bb:cc:dd:ee:ff");
        try {
            page.waitForWakeButton();
            View content = page.screen.findViewById(android.R.id.content);
            View focused = content.findFocus();
            if (focused != null) focused.clearFocus();
            // What leaving touch mode does: the window's default focus.
            assertTrue(page.screen.getWindow().getDecorView().restoreDefaultFocus());
            assertSame(page.play, content.findFocus());
        } finally {
            page.close();
        }
    }

    @Test
    public void nothingStartsAfterTheWaitTimedOutEvenIfThePcComesUpLater() throws Exception {
        Page page = new Page("aa:bb:cc:dd:ee:ff");
        try {
            page.waitForWakeButton();
            page.play.performClick();
            await(() -> Detail.woken.size() == 1);

            page.pass(WakeLaunch.TIMEOUT_MS + 2_000);
            assertEquals("the waiting note is gone", page.screen.getString(R.string.library_offline),
                    page.note.getText().toString());
            assertEquals(page.screen.getString(R.string.console_wake_and_play), page.play.getText().toString());
            assertTrue("and Play is not greyed out, to try again", page.play.isEnabled());

            page.host(true, "aa:bb:cc:dd:ee:ff");
            page.pass(5_000);
            page.readsDone();
            page.pass(1_000);
            assertTrue("a late answer starts nothing", Detail.played.isEmpty());
        } finally {
            page.close();
        }
    }

    @Test
    public void nothingStartsWhenThePageWasLeftWhileWaiting() throws Exception {
        Page page = new Page("aa:bb:cc:dd:ee:ff");
        try {
            page.waitForWakeButton();
            page.play.performClick();
            await(() -> Detail.woken.size() == 1);

            page.controller.pause();
            page.host(true, "aa:bb:cc:dd:ee:ff");
            page.pass(5_000);
            page.readsDone();
            page.pass(1_000);
            assertTrue(Detail.played.isEmpty());
            page.controller.resume();
            page.pass(5_000);
            page.readsDone();
            page.pass(1_000);
            assertTrue("and not when it comes back either", Detail.played.isEmpty());
        } finally {
            page.close();
        }
    }

    @Test
    public void whenTheServiceIsGoneAfterTheWakeTheGameDoesNotStartAndTheFailureIsShown() throws Exception {
        Page page = new Page("aa:bb:cc:dd:ee:ff");
        try {
            page.waitForWakeButton();
            page.play.performClick();
            await(() -> Detail.woken.size() == 1);

            ReflectionHelpers.setField(page.feed, "binder", null);
            page.host(true, "aa:bb:cc:dd:ee:ff");
            page.pass(1_100);
            await(() -> {
                android.app.Dialog dialog = org.robolectric.shadows.ShadowDialog.getLatestDialog();
                return dialog != null && dialog.isShowing();
            });
            assertTrue(Detail.played.isEmpty());
            androidx.appcompat.app.AlertDialog dialog =
                    (androidx.appcompat.app.AlertDialog) org.robolectric.shadows.ShadowDialog.getLatestDialog();
            assertEquals(page.screen.getString(R.string.error_manager_not_running),
                    ((TextView) dialog.findViewById(android.R.id.message)).getText().toString());
        } finally {
            page.close();
        }
    }

    @Test
    public void aPcWithoutAMacAddressOffersACheckInsteadOfPlay() throws Exception {
        Page page = new Page(null);
        try {
            String offline = page.screen.getString(R.string.library_offline);
            await(() -> page.note.getText().toString().equals(offline));
            assertTrue(page.play.isEnabled());
            assertEquals(page.screen.getString(R.string.files_refresh), page.play.getText().toString());
            page.play.performClick();
            await(() -> polls.size() == 1 && page.play.isEnabled());
            assertEquals("tower", polls.get(0));
            assertTrue(Detail.woken.isEmpty());
            assertTrue(Detail.played.isEmpty());
        } finally {
            page.close();
        }
    }

    @Test
    public void wakeOnLanDisabledOffersACheckAndSendsNoWake() throws Exception {
        PreferenceManager.getDefaultSharedPreferences(context).edit()
                .putBoolean(PreferenceConfiguration.WAKE_ON_LAN_PREF_STRING, false)
                .commit();
        Page page = new Page("aa:bb:cc:dd:ee:ff");
        try {
            String offline = page.screen.getString(R.string.library_offline);
            await(() -> page.note.getText().toString().equals(offline));
            assertTrue(page.play.isEnabled());
            assertEquals(page.screen.getString(R.string.files_refresh), page.play.getText().toString());
            page.play.performClick();
            await(() -> polls.size() == 1 && page.play.isEnabled());
            assertEquals("tower", polls.get(0));
            assertTrue(Detail.woken.isEmpty());
            assertTrue(Detail.played.isEmpty());
        } finally {
            page.close();
        }
    }

    @Test
    public void staleWakeDoesNotSendAfterLaunchPermissionWasLostAndRemovalClearsSettings() throws Exception {
        Page page = new Page("aa:bb:cc:dd:ee:ff");
        try {
            page.waitForWakeButton();
            ComputerDetails denied = new ComputerDetails(page.screen.currentHost());
            denied.permission = ComputerDetails.PERMISSION_LIST;
            page.feed.update(denied);
            page.play.performClick();
            await(() -> page.play.getText().toString().equals(page.screen.getString(R.string.files_refresh)));
            assertTrue(Detail.woken.isEmpty());
            assertTrue(Detail.played.isEmpty());
            View settings = page.screen.findViewById(R.id.detail_profile);
            assertTrue(settings.isShown());
            page.feed.forget("tower");
            assertFalse(settings.isShown());
            assertFalse(settings.performClick());
            page.play.performClick();
            assertTrue(polls.isEmpty());
            assertNull(shadowOf(page.screen).getNextStartedActivity());
        } finally {
            page.close();
        }
    }

    @Test
    public void checkingAWakeablePcCannotQueueAStartAndSettingsStillOpen() throws Exception {
        Page page = new Page("aa:bb:cc:dd:ee:ff");
        try {
            page.waitForWakeButton();
            TextView check = page.screen.findViewById(R.id.detail_stream_options);
            assertTrue(check.isShown());
            assertEquals(page.screen.getString(R.string.files_refresh), check.getText().toString());
            answer = nativeHost("tower", "Tower", true);
            check.performClick();
            check.performClick();
            assertEquals(page.screen.getString(R.string.pc_checking), check.getText().toString());
            assertFalse(page.play.isEnabled());
            View settings = page.screen.findViewById(R.id.detail_profile);
            assertTrue(settings.isShown() && settings.performClick());
            Intent intent = shadowOf(page.screen).getNextStartedActivity();
            assertEquals("tower", intent.getStringExtra("host_uuid"));
            assertEquals(11, intent.getIntExtra("app_id", -1));
            await(() -> page.play.getText().toString().equals(page.screen.getString(R.string.library_play)));
            assertEquals(Collections.singletonList("tower"), polls);
            assertTrue(Detail.woken.isEmpty());
            assertTrue(Detail.played.isEmpty());
            assertEquals(page.screen.getString(R.string.settings), check.getText().toString());
            assertEquals(page.screen.getString(R.string.game_settings_action), check.getContentDescription());
        } finally {
            page.close();
        }
    }
}

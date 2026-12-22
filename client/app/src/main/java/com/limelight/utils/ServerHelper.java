package com.limelight.utils;

import android.app.Activity;
import android.app.ActivityOptions;
import android.content.Context;
import android.content.Intent;
import android.content.res.Configuration;
import android.view.View;
import android.widget.Toast;

import com.limelight.AppView;
import com.limelight.Game;
import com.limelight.LimeLog;
import com.limelight.R;
import com.limelight.ShortcutTrampoline;
import com.limelight.binding.PlatformBinding;
import com.limelight.computers.ComputerManagerService;
import com.limelight.computers.GameAction;
import com.limelight.nativeapi.ConsoleRepository;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.JniNativeApiTransport;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeApiException;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.pin.PinGate;
import com.limelight.pin.PinLockActivity;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.http.HostHttpResponseException;
import com.limelight.nvstream.http.NvApp;
import com.limelight.nvstream.http.NvHTTP;
import com.limelight.ui.Motion;

import org.xmlpull.v1.XmlPullParserException;

import java.io.FileNotFoundException;
import java.io.IOException;
import java.io.StringReader;
import java.net.URI;
import java.net.URISyntaxException;
import java.net.UnknownHostException;
import java.security.cert.CertificateEncodingException;
import java.util.List;

/**
 * Static helpers for resolving host addresses and web UI URLs, building game launch or shortcut
 * intents, and quitting running host applications.
 */
public class ServerHelper {
    public static final String CONNECTION_TEST_SERVER = "android.conntest.moonlight-stream.org";

    public static ComputerDetails.AddressTuple getCurrentAddressFromComputer(ComputerDetails computer) throws IOException {
        if (computer.activeAddress == null) {
            throw new IOException("No active address for "+computer.name);
        }
        return computer.activeAddress;
    }

    public static String getHostSettingsUrl(ComputerDetails computer) {
        if (computer.state != ComputerDetails.State.ONLINE || !computer.caps.mayHave(HostCapabilities.Feature.WEB_UI) ||
                computer.activeAddress == null || computer.httpsPort < 0 || computer.httpsPort > 65529) {
            return null;
        }
        // Sunshine, Apollo, Vibepollo and Rubylight serve their web UI six ports above the
        // HTTPS port (the HTTP base port + 1) unless the user moved it.
        int port = computer.httpsPort == 0 ? computer.activeAddress.port + 1 : computer.httpsPort + 6;
        if (port <= 0 || port > 65535) {
            return null;
        }
        String rawHost = computer.activeAddress.address;
        if (rawHost == null || rawHost.isEmpty()) {
            return null;
        }
        for (int i = 0; i < rawHost.length(); i++) {
            char c = rawHost.charAt(i);
            if (c <= 0x20 || c >= 0x7f || c == '/' || c == '\\' || c == '?' || c == '#' || c == '@') {
                return null;
            }
        }
        String host = rawHost;
        if (host.indexOf(':') >= 0 && !(host.startsWith("[") && host.endsWith("]"))) {
            host = "[" + host + "]";
        }
        try {
            URI uri = new URI("https", null, host, port, "/", null, null);
            if (uri.getHost() == null || uri.getPort() != port) {
                return null;
            }
            return uri.toASCIIString();
        } catch (URISyntaxException e) {
            return null;
        }
    }

    public static Intent createPcShortcutIntent(Activity parent, ComputerDetails computer) {
        Intent i = new Intent(parent, ShortcutTrampoline.class);
        i.putExtra(AppView.NAME_EXTRA, computer.displayName());
        i.putExtra(AppView.UUID_EXTRA, computer.uuid);
        i.setAction(Intent.ACTION_DEFAULT);
        return i;
    }

    public static Intent createAppShortcutIntent(Activity parent, ComputerDetails computer, NvApp app) {
        return createAppShortcutIntent(parent, computer, app, null);
    }

    public static Intent createAppShortcutIntent(Activity parent, ComputerDetails computer, NvApp app, String artKey) {
        Intent i = new Intent(parent, ShortcutTrampoline.class);
        i.putExtra(AppView.NAME_EXTRA, computer.displayName());
        i.putExtra(AppView.UUID_EXTRA, computer.uuid);
        i.putExtra(Game.EXTRA_APP_NAME, app.getAppName());
        i.putExtra(Game.EXTRA_APP_ID, ""+app.getAppId());
        i.putExtra(Game.EXTRA_APP_HDR, app.isHdrSupported());
        i.putExtra(Game.EXTRA_APP_UUID, app.getAppUuid());
        i.putExtra(Game.EXTRA_MONITOR_RESUME, app.getRole() == NvApp.Role.REMOTE_MONITOR);
        String resolvedArtKey = com.limelight.grid.assets.DiskAssetLoader.isValidCacheKey(artKey) ? artKey
                : (!app.getArtVersion().isEmpty() ? app.getAssetCacheKey() : null);
        if (resolvedArtKey != null) {
            i.putExtra(Game.EXTRA_APP_ART_KEY, resolvedArtKey);
        }
        i.setAction(Intent.ACTION_DEFAULT);
        return i;
    }

    /**
     * The name of the game running on {@code computer} that starting {@code app} replaces, or null when nothing runs,
     * {@code app} is the running game, or {@code apps} does not name it. The host's confirmation prompt shows it.
     */
    static String replacedAppName(ComputerDetails computer, NvApp app, List<NvApp> apps) {
        if (apps == null || !computer.hasRunningGame()
                || app.matchesRunningApp(computer.runningGameId, computer.runningGameUuid)) {
            return null;
        }
        for (NvApp candidate : apps) {
            if (candidate.getControl() == NvApp.Control.NONE
                    && candidate.matchesRunningApp(computer.runningGameId, computer.runningGameUuid)) {
                return candidate.getAppName();
            }
        }
        return null;
    }

    /** The PC's app list as last polled or cached, or null when there is none yet. */
    private static List<NvApp> appList(Activity parent, ComputerDetails computer) {
        if (!computer.hasRunningGame()) {
            return null;
        }
        try {
            String list = computer.rawAppList != null ? computer.rawAppList : CacheHelper.readInputStreamToString(
                    CacheHelper.openCacheFileForInput(parent.getCacheDir(), "applist", computer.uuid));
            return NvHTTP.getAppListByReader(new StringReader(list), computer.caps);
        } catch (IOException | XmlPullParserException e) {
            // No list yet: the prompt says "the running app" without naming it.
            return null;
        }
    }

    /** {@code source} says what asked for the start (see {@link LaunchSource}); the stream logs it. */
    public static Intent createStartIntent(Activity parent, NvApp app, ComputerDetails computer,
                                           ComputerManagerService.ComputerManagerBinder managerBinder, String source) {
        return createStartIntent(parent, app, computer, managerBinder, true, source);
    }

    /** {@code record} false leaves the "Continue playing" entry to whoever really starts the stream (the PIN screen). */
    private static Intent createStartIntent(Activity parent, NvApp app, ComputerDetails computer,
                                            ComputerManagerService.ComputerManagerBinder managerBinder, boolean record,
                                            String source) {
        if (record && app.getRole() == NvApp.Role.STREAM) {
            // Every start goes through here, so this is the list "Continue playing" reads.
            ConsoleRepository.recordLaunch(parent, computer, app);
        }
        Intent intent = new Intent(parent, Game.class);
        intent.putExtra(Game.EXTRA_HOST, computer.activeAddress.address);
        intent.putExtra(Game.EXTRA_PORT, computer.activeAddress.port);
        intent.putExtra(Game.EXTRA_HTTPS_PORT, computer.httpsPort);
        intent.putExtra(Game.EXTRA_APP_NAME, app.getAppName());
        intent.putExtra(Game.EXTRA_APP_ART_KEY, app.getAssetCacheKey());
        intent.putExtra(Game.EXTRA_APP_ID, app.getAppId());
        intent.putExtra(Game.EXTRA_APP_HDR, app.isHdrSupported());
        intent.putExtra(Game.EXTRA_APP_UUID, app.getAppUuid());
        String stableId = app.getStableId();
        if (stableId != null && !stableId.isEmpty()) {
            intent.putExtra(Game.EXTRA_APP_STABLE_ID, stableId);
        }
        intent.putExtra(Game.EXTRA_MONITOR_RESUME, app.getRole() == NvApp.Role.REMOTE_MONITOR);
        intent.putExtra(Game.EXTRA_UNIQUEID, managerBinder.getUniqueId());
        intent.putExtra(Game.EXTRA_PC_UUID, computer.uuid);
        intent.putExtra(Game.EXTRA_SERVER_ID, computer.serverId());
        intent.putExtra(Game.EXTRA_PC_NAME, computer.displayName());
        String replaced = replacedAppName(computer, app, appList(parent, computer));
        if (replaced != null) {
            intent.putExtra(Game.EXTRA_REPLACED_APP_NAME, replaced);
        }
        LaunchSource.put(intent, source);
        try {
            if (computer.serverCert != null) {
                intent.putExtra(Game.EXTRA_SERVER_CERT, computer.serverCert.getEncoded());
            }
        } catch (CertificateEncodingException e) {
            e.printStackTrace();
        }
        return intent;
    }

    /** Starts the game; {@code source} says what asked for it (see {@link LaunchSource}). */
    public static void doStart(Activity parent, NvApp app, ComputerDetails computer,
                               ComputerManagerService.ComputerManagerBinder managerBinder, String source) {
        doStart(parent, app, computer, managerBinder, false, source);
    }

    /** Starts the game; on a TV the stream's window grows out of {@code origin}, the poster that was chosen. */
    public static void doStart(Activity parent, NvApp app, ComputerDetails computer,
                               ComputerManagerService.ComputerManagerBinder managerBinder, View origin, String source) {
        doStart(parent, app, computer, managerBinder, false, launchOptions(parent, origin), source);
    }

    /**
     * The window animation for opening a game from its poster on a TV: the system scales the new window up from the
     * poster in the compositor, in parallel with the stream starting, and nothing waits for it. None on other devices,
     * under Reduce motion, or without a poster to start from.
     */
    public static android.os.Bundle launchOptions(Activity parent, View origin) {
        boolean television = (parent.getResources().getConfiguration().uiMode & Configuration.UI_MODE_TYPE_MASK)
                == Configuration.UI_MODE_TYPE_TELEVISION;
        if (!television || origin == null || Motion.reduced(parent)) return null;
        // A library cell holds its poster inside the room for its glow: the window grows out of the poster itself.
        View poster = origin.findViewById(R.id.grid_card);
        if (poster != null) origin = poster;
        if (origin.getWidth() <= 0 || origin.getHeight() <= 0) return null;
        return ActivityOptions.makeScaleUpAnimation(origin, 0, 0, origin.getWidth(), origin.getHeight()).toBundle();
    }

    /** Starts the game; with {@code smallStreamInputOnly}, as Input-only over a small stream this device does not show. */
    public static void doStart(Activity parent, NvApp app, ComputerDetails computer,
                               ComputerManagerService.ComputerManagerBinder managerBinder, boolean smallStreamInputOnly,
                               String source) {
        doStart(parent, app, computer, managerBinder, smallStreamInputOnly, null, source);
    }

    private static void doStart(Activity parent, NvApp app, ComputerDetails computer,
                                ComputerManagerService.ComputerManagerBinder managerBinder, boolean smallStreamInputOnly,
                                android.os.Bundle options, String source) {
        if (computer.state == ComputerDetails.State.OFFLINE || computer.activeAddress == null) {
            Toast.makeText(parent, parent.getResources().getString(R.string.pair_pc_offline), Toast.LENGTH_SHORT).show();
            return;
        }
        java.util.function.BiConsumer<android.content.Context, Boolean> start =
                (from, joinRunning) -> startStream(from, parent, app, computer, managerBinder,
                        smallStreamInputOnly, joinRunning, options, source);
        if (!ContinueHereGate.handles(parent, app, computer, managerBinder,
                ContinueHereGate.plainStart(app, smallStreamInputOnly, source), start)) {
            start.accept(parent, false);
        }
    }

    /** {@code from} starts it: {@code parent}, or the application's context once {@code parent} is gone. */
    @androidx.annotation.VisibleForTesting
    static void startStream(android.content.Context from, Activity parent, NvApp app, ComputerDetails computer,
                            ComputerManagerService.ComputerManagerBinder managerBinder, boolean smallStreamInputOnly,
                            boolean joinRunning, android.os.Bundle options, String source) {
        boolean pin = PinGate.needsPinForStream(parent, computer.uuid);
        Intent intent = createStartIntent(parent, app, computer, managerBinder, !pin, source);
        if (smallStreamInputOnly) {
            intent.putExtra(Game.EXTRA_SMALL_STREAM_INPUT_ONLY, true);
        }
        if (joinRunning) {
            intent.putExtra(Game.EXTRA_JOIN_RUNNING, true);
        }
        startFrom(from, pin ? PinLockActivity.forStream(parent, intent, computer, app) : intent, options);
    }

    @androidx.annotation.VisibleForTesting
    static void startFrom(android.content.Context from, Intent intent, android.os.Bundle options) {
        // Only an activity starts into its own task.
        if (!(from instanceof Activity)) intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        from.startActivity(intent, options);
    }

    public static void doQuit(final Activity parent,
                              final ComputerDetails computer,
                              final NvApp app,
                              final ComputerManagerService.ComputerManagerBinder managerBinder,
                              final Runnable onComplete) {
        doQuitReporting(parent, computer, app, managerBinder, ok -> {
            if (onComplete != null) {
                onComplete.run();
            }
        });
    }

    /**
     * What a failed quit tells the player: what happened and what to try, in their language. {@code error} is null when
     * the PC answered but did not quit the game.
     */
    static String quitFailure(Context context, String appName, Exception error) {
        if (error instanceof NativeApiException
                && "not_session_owner".equals(((NativeApiException) error).getCode())) {
            // Only once the PC's library no longer has the named game running: see closeGameIfAllowed.
            return context.getString(R.string.library_replace_changed);
        }
        if (error instanceof HostHttpResponseException && ((HostHttpResponseException) error).getErrorCode() == 599) {
            // The host lets only the device that started the session end it.
            return context.getString(R.string.applist_quit_other_device);
        }
        if (error instanceof UnknownHostException) {
            return context.getString(R.string.error_unknown_host);
        }
        if (error instanceof FileNotFoundException) {
            return context.getString(R.string.error_404);
        }
        return context.getString(R.string.applist_quit_fail_check, appName);
    }

    /** Says that {@code app} is being quit, as {@link #doQuitReporting} does when it begins. */
    public static Toast showQuitting(Activity parent, NvApp app) {
        Toast toast = Toast.makeText(parent, parent.getResources().getString(R.string.applist_quit_app) + " " + app.getAppName() + "...", Toast.LENGTH_SHORT);
        toast.show();
        return toast;
    }

    /** Like the plain quit, but {@code onDone} learns whether the host closed the game; it runs on any thread. */
    public static void doQuitReporting(final Activity parent,
                              final ComputerDetails computer,
                              final NvApp app,
                              final ComputerManagerService.ComputerManagerBinder managerBinder,
                              final java.util.function.Consumer<Boolean> onDone) {
        if (!computer.hasPermission(ComputerDetails.PERMISSION_LAUNCH)) {
            GameAction.say(parent, R.string.host_launch_permission_denied);
            onDone.accept(false);
            return;
        }
        showQuitting(parent, app);
        new Thread(new Runnable() {
            @Override
            public void run() {
                NvHTTP httpConn;
                String message;
                boolean quit = false;
                try {
                    boolean closed = false;
                    if (app.getRole() == NvApp.Role.STREAM && computer.caps.has(HostCapabilities.Feature.NATIVE_API)) {
                        // Close game needs host control; without it the classic Quit app below still works.
                        HostEndpoint endpoint = HostEndpoint.of(computer, managerBinder.getUniqueId(),
                                PlatformBinding.getCryptoProvider(parent));
                        closed = endpoint != null && new NativeApiClient(new JniNativeApiTransport(), endpoint)
                                .closeGameIfAllowed(app);
                    }
                    if (closed) {
                        quit = true;
                        message = parent.getResources().getString(R.string.applist_quit_success) + " " + app.getAppName();
                    } else {
                        httpConn = new NvHTTP(ServerHelper.getCurrentAddressFromComputer(computer), computer.httpsPort,
                                managerBinder.getUniqueId(), computer.serverCert, PlatformBinding.getCryptoProvider(parent));
                        if (app.getRole() != NvApp.Role.STREAM ? httpConn.disconnectRole(app.getRole()) : httpConn.quitApp()) {
                            quit = true;
                            message = parent.getResources().getString(R.string.applist_quit_success) + " " + app.getAppName();
                        } else {
                            message = quitFailure(parent, app.getAppName(), null);
                        }
                    }
                } catch (NativeApiException | IOException | XmlPullParserException e) {
                    // The error's own wording is for the log; the player is told what happened and what to try.
                    LimeLog.warning("Quit failed: " + e);
                    message = quitFailure(parent, app.getAppName(), e);
                } finally {
                    onDone.accept(quit);
                }

                final String toastMessage = message;
                parent.runOnUiThread(new Runnable() {
                    @Override
                    public void run() {
                        Toast.makeText(parent, toastMessage, Toast.LENGTH_LONG).show();
                    }
                });
            }
        }).start();
    }
}

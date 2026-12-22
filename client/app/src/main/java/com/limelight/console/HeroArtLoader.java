package com.limelight.console;

import android.app.Activity;
import android.app.Application;
import android.content.ComponentCallbacks2;
import android.content.Context;
import android.content.res.Configuration;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.LruCache;

import com.limelight.LimeLog;
import com.limelight.binding.PlatformBinding;
import com.limelight.grid.assets.ArtworkVersions;
import com.limelight.grid.assets.DiskAssetLoader;
import com.limelight.grid.assets.MemoryAssetLoader;
import com.limelight.nativeapi.ConsoleSnapshot;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.nvstream.http.NvHTTP;
import com.limelight.utils.ServerHelper;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.Executor;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.Consumer;

/**
 * Wide hero artwork loader with bounded memory cache and disk cache under {@code cacheDir/heroart}.
 * Tries the decoded cache, the host's advertised hero (disk then network), then configured SteamGridDB art.
 * Coalesces concurrent callbacks per key, only caches 404 ({@link FileNotFoundException}) misses, closes
 * {@link NvHTTP} deterministically, and bounds decoded dimensions on both axes.
 */
final class HeroArtLoader {
    static final int MAX_HERO_SIDE_PX = 1280;
    private static final int CACHE_MAX_BYTES = 24 * 1024 * 1024;

    private static final LruCache<String, Bitmap> MEMORY = new LruCache<String, Bitmap>(CACHE_MAX_BYTES) {
        @Override
        protected int sizeOf(String key, Bitmap value) {
            return Math.max(1, value.getAllocationByteCount());
        }
    };

    private static final ThreadPoolExecutor WORKER = createWorker();
    private static final AtomicBoolean TRIM_REGISTERED = new AtomicBoolean(false);

    private static ThreadPoolExecutor createWorker() {
        ThreadPoolExecutor pool = new ThreadPoolExecutor(2, 2, 30, TimeUnit.SECONDS,
                new LinkedBlockingQueue<>(), task -> {
                    Thread t = new Thread(task, "hero-art-io");
                    t.setDaemon(true);
                    t.setPriority(Thread.NORM_PRIORITY - 1);
                    return t;
                });
        pool.allowCoreThreadTimeOut(true);
        return pool;
    }

    /** Host fetch strategy (replaceable in unit tests). */
    interface HostFetcher {
        /** Returns encoded hero bytes from host, or throws {@link FileNotFoundException} on 404 or {@link IOException} on transient errors. */
        byte[] fetch(ComputerDetails host, NvApp app) throws IOException;
    }

    private final Context context;
    private final String uniqueId;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final Map<String, List<Consumer<Bitmap>>> inFlight = new HashMap<>();
    private final Set<String> missingHostHeroes = ConcurrentHashMap.newKeySet();
    private Executor worker = WORKER;
    private HostFetcher fetcher;
    private volatile boolean released;

    HeroArtLoader(Context context, String uniqueId) {
        Context app = context != null ? context.getApplicationContext() : null;
        this.context = app != null ? app : context;
        this.uniqueId = uniqueId;
        this.fetcher = this::defaultFetchHostHeroBytes;
        ensureTrimRegistered(this.context);
    }

    /** Hooks Application memory trim and stream-start lifecycle events without coupling Game/Application directly. */
    static void ensureTrimRegistered(Context context) {
        if (!(context instanceof Application) || !TRIM_REGISTERED.compareAndSet(false, true)) {
            return;
        }
        Application app = (Application) context;
        app.registerComponentCallbacks(new ComponentCallbacks2() {
            @Override
            public void onTrimMemory(int level) {
                handleTrimMemory(level);
            }

            @Override
            public void onConfigurationChanged(Configuration newConfig) {
            }

            @Override
            public void onLowMemory() {
                handleLowMemory();
            }
        });
        app.registerActivityLifecycleCallbacks(new Application.ActivityLifecycleCallbacks() {
            @Override
            public void onActivityCreated(Activity activity, Bundle savedInstanceState) {
                Package pkg = activity.getClass().getPackage();
                if (pkg != null
                        && "com.limelight".equals(pkg.getName())
                        && "Game".equals(activity.getClass().getSimpleName())) {
                    trimForStreaming();
                }
            }

            @Override public void onActivityStarted(Activity activity) { }
            @Override public void onActivityResumed(Activity activity) { }
            @Override public void onActivityPaused(Activity activity) { }
            @Override public void onActivityStopped(Activity activity) { }
            @Override public void onActivitySaveInstanceState(Activity activity, Bundle outState) { }
            @Override public void onActivityDestroyed(Activity activity) { }
        });
    }

    static void handleTrimMemory(int level) {
        if (level >= ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN
                || level == ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW
                || level == ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL) {
            MEMORY.evictAll();
            CoverLoaders.clearMemoryCache();
            MemoryAssetLoader.trimMemory(level >= ComponentCallbacks2.TRIM_MEMORY_BACKGROUND
                    || level == ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL);
        } else if (level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_MODERATE) {
            MEMORY.trimToSize(Math.max(1, CACHE_MAX_BYTES / 2));
            CoverLoaders.trimMemoryCache(8 * 1024 * 1024);
            MemoryAssetLoader.trimMemory(false);
        }
    }

    static void handleLowMemory() {
        MEMORY.evictAll();
        CoverLoaders.clearMemoryCache();
        MemoryAssetLoader.trimMemory(true);
    }

    static void trimForStreaming() {
        MEMORY.evictAll();
        CoverLoaders.clearMemoryCache();
        MemoryAssetLoader.trimMemory(false);
    }

    static int memoryCacheSizeForTest() {
        return MEMORY.size();
    }

    /** For tests: overrides worker executor and host network fetcher. */
    void setTestHooks(Executor worker, HostFetcher fetcher) {
        if (worker != null) this.worker = worker;
        if (fetcher != null) this.fetcher = fetcher;
    }

    /** For tests: inspects whether {@code key} has been marked definitively missing (404). */
    boolean isMarkedMissingForTest(String key) {
        return missingHostHeroes.contains(key);
    }

    /** Clears the shared decoded hero bitmap cache (for tests). */
    static void clearMemoryCache() {
        MEMORY.evictAll();
    }

    /** Cache key combining host identity, app asset key, and hero path version. */
    static String keyOf(ComputerDetails host, NvApp app, ConsoleSnapshot.Source source) {
        String hostId = host == null || host.uuid == null ? "local" : host.uuid;
        String appKey = app == null ? "" : app.getAssetCacheKey();
        String path = source == null || source.heroPath == null ? "" : Integer.toHexString(source.heroPath.hashCode());
        return hostId + ":" + appKey + ":" + path;
    }

    /** Returns an already-decoded hero bitmap from memory without doing I/O, or null. */
    Bitmap peek(ComputerDetails host, NvApp app, ConsoleSnapshot.Source source) {
        if (app == null) return null;
        Bitmap cached = MEMORY.get(keyOf(host, app, source));
        return cached != null && !cached.isRecycled() ? cached : null;
    }

    /** Cancels pending UI deliveries and clears queued callback references when the hosting screen goes away. */
    void release() {
        released = true;
        synchronized (inFlight) {
            inFlight.clear();
        }
        main.removeCallbacksAndMessages(null);
    }

    /**
     * Resolves wide hero art asynchronously. Invokes every queued {@code onReady} callback on
     * the main thread if a crisp wide hero bitmap was loaded.
     */
    void load(ComputerDetails host, NvApp app, ConsoleSnapshot.Source source, Consumer<Bitmap> onReady) {
        if (released || app == null || onReady == null) return;
        String key = keyOf(host, app, source);
        Bitmap mem = MEMORY.get(key);
        if (mem != null && !mem.isRecycled()) {
            onReady.accept(mem);
            return;
        }
        boolean tryHost = host != null && source != null && source.heroPath != null && !source.heroPath.isEmpty()
                && !missingHostHeroes.contains(key);
        boolean checkInfoHero = GameInfo.coverWanted(context);
        if (!tryHost && !checkInfoHero) return;

        synchronized (inFlight) {
            List<Consumer<Bitmap>> existing = inFlight.get(key);
            if (existing != null) {
                existing.add(onReady);
                return;
            }
            List<Consumer<Bitmap>> callbacks = new ArrayList<>(2);
            callbacks.add(onReady);
            inFlight.put(key, callbacks);
        }

        worker.execute(() -> {
            if (released) {
                synchronized (inFlight) {
                    inFlight.remove(key);
                }
                return;
            }
            Bitmap loaded = null;
            try {
                if (tryHost) {
                    File disk = diskFile(host, app, source);
                    if (disk.isFile() && disk.length() > 0) {
                        loaded = decodeBounded(disk);
                        if (loaded != null) ArtworkVersions.used(disk);
                    }
                    if (loaded == null && !released) {
                        try {
                            loaded = fetchHostHero(host, app, disk);
                        } catch (FileNotFoundException notFound) {
                            // A host 404 says nothing about a hero fetched later on the game page.
                            missingHostHeroes.add(key);
                        } catch (IOException transientError) {
                            // Transient network/timeout error: never poison missing cache so next navigation retries.
                            LimeLog.warning("Hero art transient fetch error: " + transientError.getClass().getSimpleName());
                        }
                    }
                }
                if (loaded == null && checkInfoHero && !released) {
                    GameInfo info = GameInfo.get(context);
                    GameInfo.Game lookup = GameInfo.Game.of(app);
                    File infoHero = tryHost && !missingHostHeroes.contains(key)
                            ? info.cachedHero(lookup) : info.fetchHero(lookup);
                    if (infoHero != null && !released) loaded = decodeBounded(infoHero);
                }
                if (loaded != null) {
                    MEMORY.put(key, loaded);
                }
            } catch (RuntimeException | OutOfMemoryError e) {
                LimeLog.warning("Hero art load failed: " + e.getClass().getSimpleName());
            } finally {
                List<Consumer<Bitmap>> callbacks;
                synchronized (inFlight) {
                    callbacks = inFlight.remove(key);
                }
                if (!released && loaded != null && callbacks != null && !callbacks.isEmpty()) {
                    final Bitmap ready = loaded;
                    Runnable deliver = () -> {
                        if (released) return;
                        for (Consumer<Bitmap> cb : callbacks) {
                            cb.accept(ready);
                        }
                    };
                    if (Looper.myLooper() == Looper.getMainLooper()) {
                        deliver.run();
                    } else {
                        main.post(deliver);
                    }
                }
            }
        });
    }

    private File diskFile(ComputerDetails host, NvApp app, ConsoleSnapshot.Source source) {
        String hostDir = sanitize(host.uuid != null ? host.uuid : "host");
        String hash = sanitize(app.getAssetCacheKey() + "_" + Integer.toHexString(source.heroPath.hashCode()));
        return new File(new File(new File(context.getCacheDir(), DiskAssetLoader.WIDE_ART_DIRECTORY), hostDir),
                hash + ".img");
    }

    private Bitmap fetchHostHero(ComputerDetails host, NvApp app, File target) throws IOException {
        if (host.activeAddress == null) return null;
        try {
            byte[] bytes = fetcher.fetch(host, app);
            if (bytes == null || bytes.length == 0) return null;
            writeAtomic(bytes, target);
            ArtworkVersions.deleteUnused(target.getParentFile());
            return decodeBounded(bytes);
        } catch (UnsatisfiedLinkError ignored) {
            return null;
        }
    }

    private byte[] defaultFetchHostHeroBytes(ComputerDetails host, NvApp app) throws IOException {
        try (NvHTTP http = new NvHTTP(ServerHelper.getCurrentAddressFromComputer(host),
                host.httpsPort, uniqueId, host.serverCert,
                PlatformBinding.getCryptoProvider(context));
             InputStream in = http.getHeroArt(app)) {
            return readBytes(in);
        }
    }

    private static Bitmap decodeBounded(File file) {
        BitmapFactory.Options bounds = new BitmapFactory.Options();
        bounds.inJustDecodeBounds = true;
        BitmapFactory.decodeFile(file.getAbsolutePath(), bounds);
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null;
        BitmapFactory.Options opts = new BitmapFactory.Options();
        opts.inSampleSize = sampleSize(bounds.outWidth, bounds.outHeight);
        return BitmapFactory.decodeFile(file.getAbsolutePath(), opts);
    }

    private static Bitmap decodeBounded(byte[] bytes) {
        BitmapFactory.Options bounds = new BitmapFactory.Options();
        bounds.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(bytes, 0, bytes.length, bounds);
        if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null;
        BitmapFactory.Options opts = new BitmapFactory.Options();
        opts.inSampleSize = sampleSize(bounds.outWidth, bounds.outHeight);
        return BitmapFactory.decodeByteArray(bytes, 0, bytes.length, opts);
    }

    /** Power-of-two downsample factor bounding the larger of width and height to {@link #MAX_HERO_SIDE_PX}. */
    static int sampleSize(int width, int height) {
        int maxDim = Math.max(width, height);
        int sample = 1;
        while (maxDim / (sample * 2) >= MAX_HERO_SIDE_PX) {
            sample *= 2;
        }
        return sample;
    }

    private static byte[] readBytes(InputStream in) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[16 * 1024];
        int n;
        while ((n = in.read(buf)) > 0) {
            out.write(buf, 0, n);
        }
        return out.toByteArray();
    }

    private static void writeAtomic(byte[] bytes, File target) {
        File tmp = null;
        try {
            File parent = target.getParentFile();
            if (parent != null && !parent.isDirectory() && !parent.mkdirs()) return;
            tmp = File.createTempFile("hero-", ".tmp", parent);
            try (FileOutputStream fos = new FileOutputStream(tmp)) {
                fos.write(bytes);
            }
            if (!tmp.renameTo(target)) {
                if (target.exists()) target.delete();
                tmp.renameTo(target);
            }
            tmp = null;
        } catch (IOException ignored) {
            // Disk cache failure is non-fatal; decoded bitmap still renders from memory.
        } finally {
            if (tmp != null) tmp.delete();
        }
    }

    private static String sanitize(String raw) {
        return raw.replaceAll("[^a-zA-Z0-9._-]", "_");
    }
}

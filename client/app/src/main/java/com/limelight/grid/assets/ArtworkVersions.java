package com.limelight.grid.assets;

import java.io.File;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.TimeUnit;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * When cached artwork goes: the one rule for the covers and the wide artwork kept in a folder per PC. Each version of a
 * game's artwork has a key, and so a file, of its own. A file nobody has seen for 60 days is deleted, but never the
 * newest of its game: that one is current, and shown while the PC is off.
 */
public final class ArtworkVersions {
    private static final long UNUSED_AGE_MS = TimeUnit.DAYS.toMillis(60);
    private static final long USE_STEP_MS = TimeUnit.DAYS.toMillis(1);
    // A cover is <app ID>[-<version>].png, wide artwork <app ID>[-<version>]_<path hash>.img.
    private static final Pattern NAME = Pattern.compile("(-?[0-9]+)(?:[-_].*)?\\.(?:png|img)");

    private ArtworkVersions() {
    }

    /** The app ID in an artwork file's name, or null for any other file, such as an unfinished download. */
    static String gameOf(String name) {
        Matcher matcher = NAME.matcher(name);
        return matcher.matches() ? matcher.group(1) : null;
    }

    /** Notes that {@code file} is shown: its time is when it was last used, to the day. */
    public static void used(File file) {
        long now = System.currentTimeMillis();
        if (now - file.lastModified() > USE_STEP_MS) file.setLastModified(now);
    }

    /** Applies the rule to one PC's folder, after a file was saved there. Reads the disk, so off the main thread. */
    public static void deleteUnused(File dir) {
        String[] names = dir == null ? null : dir.list();
        if (names == null) return;
        long cutoff = System.currentTimeMillis() - UNUSED_AGE_MS;
        Map<String, List<File>> games = new HashMap<>();
        for (String name : names) {
            String game = gameOf(name);
            File file = new File(dir, name);
            if (game == null) {
                if (file.lastModified() < cutoff) file.delete();
            } else if (!game.equals("0")) {
                // ID 0 names no game: a host may list several under it.
                games.computeIfAbsent(game, id -> new ArrayList<>(1)).add(file);
            }
        }
        for (List<File> versions : games.values()) {
            if (versions.size() > 1) deleteUnused(versions, cutoff);
        }
    }

    private static void deleteUnused(List<File> versions, long cutoff) {
        // The PC's grey stand-in replaces no cover. It is tiny and tells that there is none, so it stays too.
        versions.removeIf(PlaceholderArt::matches);
        File newest = null;
        for (File file : versions) {
            if (newest == null || file.lastModified() > newest.lastModified()) newest = file;
        }
        for (File file : versions) {
            if (file != newest && file.lastModified() < cutoff) file.delete();
        }
    }
}

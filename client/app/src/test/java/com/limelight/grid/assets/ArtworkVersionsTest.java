package com.limelight.grid.assets;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

import java.io.File;
import java.io.IOException;
import java.nio.file.Files;
import java.util.Set;
import java.util.TreeSet;
import java.util.concurrent.TimeUnit;

/** Which files of a PC's artwork folder the 60-day rule deletes, for covers and wide artwork alike. */
public class ArtworkVersionsTest {
    private static final String V1 = "11111111-1111-1111-1111-111111111111";
    private static final String V2 = "22222222-2222-2222-2222-222222222222";
    private static final String V3 = "33333333-3333-3333-3333-333333333333";
    @Rule public TemporaryFolder temporary = new TemporaryFolder();

    private File file(String name, int daysAgo) throws IOException {
        File file = temporary.newFile(name);
        assertTrue(file.setLastModified(System.currentTimeMillis() - TimeUnit.DAYS.toMillis(daysAgo)));
        return file;
    }

    private Set<String> left() {
        ArtworkVersions.deleteUnused(temporary.getRoot());
        return new TreeSet<>(Set.of(temporary.getRoot().list()));
    }

    @Test
    public void onlyOldVersionsBesideANewerOneGo() throws Exception {
        file("42-" + V1 + ".png", 200);
        file("42-" + V2 + ".png", 59);
        file("42-" + V3 + ".png", 1);
        file("9-" + V1 + "_1a2b.img", 90);
        file("9-" + V2 + "_3c4d.img", 1);
        // Another game, whose ID starts with the same digit.
        file("4-" + V1 + ".png", 200);
        assertEquals(new TreeSet<>(Set.of("42-" + V2 + ".png", "42-" + V3 + ".png", "9-" + V2 + "_3c4d.img",
                "4-" + V1 + ".png")), left());
    }

    @Test
    public void theNewestOfAGameStaysHoweverOldItIs() throws Exception {
        file("7.png", 400);
        file("-5-" + V1 + ".png", 400);
        file("-5-" + V2 + ".png", 300);
        assertEquals(new TreeSet<>(Set.of("7.png", "-5-" + V2 + ".png")), left());
    }

    @Test
    public void thePcsGreyStandInReplacesNoCover() throws Exception {
        file("12-" + V1 + ".png", 200);
        File grey = file("12-" + V2 + ".png", 0);
        Files.write(grey.toPath(), Files.readAllBytes(
                new File("../protocol/client/tests/fixtures/box-placeholder.png").toPath()));
        assertEquals(new TreeSet<>(Set.of("12-" + V1 + ".png", "12-" + V2 + ".png")), left());
    }

    @Test
    public void idZeroNamesNoGameAndOnlyOldUnfinishedDownloadsGo() throws Exception {
        file("0-" + V1 + ".png", 200);
        file("0-" + V2 + ".png", 1);
        file("boxart-1.tmp", 200);
        file("42-" + V1 + ".png.hubtmp", 200);
        file("hero-2.tmp", 0);
        assertEquals(new TreeSet<>(Set.of("0-" + V1 + ".png", "0-" + V2 + ".png", "hero-2.tmp")), left());
    }

    @Test
    public void aFileIsUsedToTheDay() throws Exception {
        File old = file("1.png", 3);
        ArtworkVersions.used(old);
        assertTrue(System.currentTimeMillis() - old.lastModified() < TimeUnit.HOURS.toMillis(1));
        File today = file("2.png", 0);
        long time = today.lastModified();
        ArtworkVersions.used(today);
        assertEquals(time, today.lastModified());
    }

    @Test
    public void theGameIsReadFromTheName() {
        assertEquals("42", ArtworkVersions.gameOf("42.png"));
        assertEquals("-42", ArtworkVersions.gameOf("-42-" + V1 + "_ff.img"));
        assertNull(ArtworkVersions.gameOf("42-" + V1 + ".png.hubtmp"));
        assertNull(ArtworkVersions.gameOf("poster-1.png"));
    }
}

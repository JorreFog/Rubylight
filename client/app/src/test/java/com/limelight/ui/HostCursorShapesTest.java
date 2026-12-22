package com.limelight.ui;

import android.app.Application;
import android.content.Context;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.Drawable;
import android.os.Handler;
import android.view.View;

import com.limelight.binding.input.touch.CursorShapeMessage;
import com.limelight.binding.input.touch.TrackpadPointer;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;
import org.robolectric.shadows.ShadowLooper;
import org.robolectric.util.ReflectionHelpers;

import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 30, application = Application.class)
public class HostCursorShapesTest {
    private static final class CountingCursorView extends LocalCursorView {
        int shapes;
        int moves;
        float hotspotX;

        CountingCursorView(Context context) {
            super(context);
        }

        @Override public void setCursor(Drawable cursor, float hotspotX, float hotspotY) {
            shapes++;
            this.hotspotX = hotspotX;
            super.setCursor(cursor, hotspotX, hotspotY);
        }

        @Override public void moveTo(float x, float y) {
            moves++;
            super.moveTo(x, y);
        }
    }

    // An RGBA IMAGE message (docs/protocol/cursor-shape.md) of a 16x16 cursor at 100% scale.
    private static byte[] image(int id, int hotspotX) {
        int width = 16, height = 16;
        byte[] message = new byte[CursorShapeMessage.HEADER_BYTES + CursorShapeMessage.IMAGE_HEADER_BYTES + width * height * 4];
        message[0] = 1;
        message[1] = 3;
        message[4] = (byte) id;
        int[] fields = {width, height, hotspotX, 0};
        for (int i = 0; i < fields.length; i++) message[8 + i * 2] = (byte) fields[i];
        message[16] = (byte) CursorShapeMessage.FORMAT_RGBA8888;
        message[18] = 100;
        return message;
    }

    @Test public void aBurstOfShapesReachesTheScreenAsItsNewestOnly() throws Exception {
        Context context = RuntimeEnvironment.getApplication();
        CountingCursorView cursor = new CountingCursorView(context);
        TrackpadPointer pointer = new TrackpadPointer(null, new View(context), cursor, false, null, null);
        HostCursorShapes shapes = new HostCursorShapes(context.getResources(), cursor, pointer, () -> fail("rejected"));
        try {
            cursor.shapes = 0;
            for (int i = 0; i < 10; i++) shapes.accept(image(i + 1, i));
            CountDownLatch decoded = new CountDownLatch(1);
            ((Handler) ReflectionHelpers.getField(shapes, "decoder")).post(decoded::countDown);
            assertTrue(decoded.await(5, TimeUnit.SECONDS));
            ShadowLooper.idleMainLooper();
            assertEquals(1, cursor.shapes);
            assertEquals(9, cursor.hotspotX, 1e-3);
        } finally {
            shapes.close();
        }
    }

    // A HIDE or DEFAULT message: header only, id 0.
    private static byte[] plain(CursorShapeMessage.Kind kind) {
        byte[] message = new byte[CursorShapeMessage.HEADER_BYTES];
        message[0] = 1;
        message[1] = (byte) kind.ordinal();
        return message;
    }

    private static void decoded(HostCursorShapes shapes) throws InterruptedException {
        CountDownLatch decoded = new CountDownLatch(1);
        ((Handler) ReflectionHelpers.getField(shapes, "decoder")).post(decoded::countDown);
        assertTrue(decoded.await(5, TimeUnit.SECONDS));
        ShadowLooper.idleMainLooper();
    }

    @Test public void aHideWaitsForAShowThatCancelsIt() throws Exception {
        Context context = RuntimeEnvironment.getApplication();
        LocalCursorView cursor = new LocalCursorView(context);
        TrackpadPointer pointer = new TrackpadPointer(null, new View(context), cursor, false, null, null);
        HostCursorShapes shapes = new HostCursorShapes(context.getResources(), cursor, pointer, () -> fail("rejected"));
        try {
            // Hidden and shown again within the delay: never hidden, so no flicker.
            shapes.accept(plain(CursorShapeMessage.Kind.HIDE));
            decoded(shapes);
            ShadowLooper.idleMainLooper(HostCursorShapes.HIDE_DELAY_MS - 50, TimeUnit.MILLISECONDS);
            assertFalse((boolean) ReflectionHelpers.getField(pointer, "hostCursorHidden"));
            shapes.accept(plain(CursorShapeMessage.Kind.DEFAULT));
            decoded(shapes);
            ShadowLooper.idleMainLooper(HostCursorShapes.HIDE_DELAY_MS, TimeUnit.MILLISECONDS);
            assertFalse((boolean) ReflectionHelpers.getField(pointer, "hostCursorHidden"));

            // A hide that stands takes effect once the delay is out, and a second does not put it off.
            shapes.accept(plain(CursorShapeMessage.Kind.HIDE));
            decoded(shapes);
            ShadowLooper.idleMainLooper(HostCursorShapes.HIDE_DELAY_MS - 50, TimeUnit.MILLISECONDS);
            shapes.accept(plain(CursorShapeMessage.Kind.HIDE));
            decoded(shapes);
            ShadowLooper.idleMainLooper(50, TimeUnit.MILLISECONDS);
            assertTrue((boolean) ReflectionHelpers.getField(pointer, "hostCursorHidden"));
        } finally {
            shapes.close();
        }
    }

    /** Automatic mouse mode: a host image is as large as the PC's cursor in the video, whatever the screen's density. */
    @Test public void atVideoSizeAnImageScalesWithThePicture() throws Exception {
        Context context = RuntimeEnvironment.getApplication();
        LocalCursorView cursor = new LocalCursorView(context);
        TrackpadPointer pointer = new TrackpadPointer(null, new View(context), cursor, false, null, null);
        HostCursorShapes shapes = new HostCursorShapes(context.getResources(), cursor, pointer, () -> fail("rejected"), true);
        try {
            shapes.accept(image(1, 8));
            decoded(shapes);
            cursor.measure(0, 0);
            assertEquals(16, cursor.getMeasuredWidth());
            assertEquals(16, cursor.getMeasuredHeight());
            assertEquals(8f, (float) ReflectionHelpers.getField(cursor, "hotspotX"), 1e-3f);
            // A 1080p stream drawn 2160 pixels high: one stream pixel takes two.
            cursor.setStreamScale(2f);
            cursor.measure(0, 0);
            assertEquals(32, cursor.getMeasuredWidth());
            assertEquals(32, cursor.getMeasuredHeight());
            assertEquals(16f, (float) ReflectionHelpers.getField(cursor, "hotspotX"), 1e-3f);
            // Nightjar's own arrow keeps its size.
            cursor.setDefaultCursor();
            cursor.measure(0, 0);
            assertEquals(context.getDrawable(com.limelight.R.drawable.ic_local_cursor).getIntrinsicWidth(), cursor.getMeasuredWidth());
        } finally {
            shapes.close();
        }
    }

    // A 16-pixel image the host shrank from a cursor twice as large, with the hotspot in its middle.
    private static byte[] shrunkImage(int id, int scalePercent) {
        byte[] small = image(id, 8);
        byte[] message = new byte[CursorShapeMessage.HEADER_BYTES + CursorShapeMessage.IMAGE_HEADER_BYTES_V2 + 16 * 16 * 4];
        System.arraycopy(small, 0, message, 0, CursorShapeMessage.HEADER_BYTES + CursorShapeMessage.IMAGE_HEADER_BYTES);
        message[0] = 2;
        message[18] = (byte) scalePercent;
        message[20] = 32;
        message[22] = 32;
        return message;
    }

    /** nightjar#232: the scale sent with a shrunk cursor stops at 100%, so the cursor of a 100% display came out small. */
    @Test public void aCursorTheHostShrankKeepsItsSizeOnAnUnscaledDisplay() throws Exception {
        Context context = RuntimeEnvironment.getApplication();
        LocalCursorView cursor = new LocalCursorView(context);
        TrackpadPointer pointer = new TrackpadPointer(null, new View(context), cursor, false, null, null);
        HostCursorShapes shapes = new HostCursorShapes(context.getResources(), cursor, pointer, () -> fail("rejected"));
        float density = context.getResources().getDisplayMetrics().density;
        try {
            // The scale of the host's display, from an ordinary cursor (0: none came yet, so the shrunk one keeps
            // the size it was sent with), the scale sent with the shrunk one, and its size here in dp.
            float[][] cases = {{0, 100, 16}, {100, 100, 32}, {150, 100, 32 / 1.5f}, {200, 100, 16}, {250, 125, 16 / 1.25f}};
            for (int i = 0; i < cases.length; i++) {
                if (cases[i][0] != 0) {
                    byte[] ordinary = image(10 + i, 0);
                    ordinary[18] = (byte) (int) cases[i][0];
                    shapes.accept(ordinary);
                }
                shapes.accept(shrunkImage(20 + i, (int) cases[i][1]));
                decoded(shapes);
                cursor.measure(0, 0);
                assertEquals(Math.round(cases[i][2] * density), cursor.getMeasuredWidth());
                assertEquals(cursor.getMeasuredWidth() / 2f,
                        (float) ReflectionHelpers.getField(cursor, "hotspotX"), 0.51f);
            }
        } finally {
            shapes.close();
        }
    }

    /** The arrow usually comes first and is shown again from the cache: it must not stay smaller than the others. */
    @Test public void aShrunkCursorGetsItsFullSizeOnceTheDisplaysScaleIsKnown() throws Exception {
        Context context = RuntimeEnvironment.getApplication();
        LocalCursorView cursor = new LocalCursorView(context);
        TrackpadPointer pointer = new TrackpadPointer(null, new View(context), cursor, false, null, null);
        float density = context.getResources().getDisplayMetrics().density;
        byte[] ordinary = image(2, 0);
        ordinary[18] = (byte) 150;
        // A shrunk image above 100% tells the scale too: 110 * 32 / 16 = 220%.
        byte[][] tellsTheScale = {ordinary, shrunkImage(3, 110)};
        float[] size = {64 / 1.5f, 64 / 2.2f};
        // The arrow: 64 pixels on the host, sent with 16.
        byte[] arrow = shrunkImage(1, 100);
        arrow[20] = arrow[22] = 64;
        for (int i = 0; i < tellsTheScale.length; i++) {
            HostCursorShapes shapes = new HostCursorShapes(context.getResources(), cursor, pointer, () -> fail("rejected"));
            try {
                shapes.accept(arrow);
                decoded(shapes);
                cursor.measure(0, 0);
                assertEquals(Math.round(16 * density), cursor.getMeasuredWidth());
                shapes.accept(tellsTheScale[i]);
                byte[] show = plain(CursorShapeMessage.Kind.SHOW);
                show[4] = 1;
                shapes.accept(show);
                decoded(shapes);
                cursor.measure(0, 0);
                assertEquals(Math.round(size[i] * density), cursor.getMeasuredWidth());
                assertEquals(cursor.getMeasuredWidth() / 2f,
                        (float) ReflectionHelpers.getField(cursor, "hotspotX"), 0.51f);
            } finally {
                shapes.close();
            }
        }
    }

    @Test public void onlyANewCursorSizeLaysTheViewOutAgain() {
        Context context = RuntimeEnvironment.getApplication();
        LocalCursorView cursor = new LocalCursorView(context);
        cursor.measure(0, 0);
        cursor.layout(0, 0, cursor.getMeasuredWidth(), cursor.getMeasuredHeight());
        ColorDrawable small = new ColorDrawable() {
            @Override public int getIntrinsicWidth() { return 16; }
            @Override public int getIntrinsicHeight() { return 16; }
        };
        cursor.setCursor(small, 0, 0);
        assertTrue(cursor.isLayoutRequested());
        cursor.measure(0, 0);
        cursor.layout(0, 0, 16, 16);
        assertFalse(cursor.isLayoutRequested());

        ColorDrawable sameSize = new ColorDrawable() {
            @Override public int getIntrinsicWidth() { return 16; }
            @Override public int getIntrinsicHeight() { return 16; }
        };
        cursor.setCursor(sameSize, 2, 2);
        assertFalse(cursor.isLayoutRequested());
    }

    @Test public void acceptPositionCoalescesBurstAndStopsAfterClose() {
        Context context = RuntimeEnvironment.getApplication();
        View streamView = new View(context);
        streamView.layout(0, 0, 1000, 500);
        CountingCursorView cursor = new CountingCursorView(context);
        TrackpadPointer pointer = new TrackpadPointer(null, streamView, cursor, false, null, null);
        pointer.setReferenceSize(1000, 500);
        pointer.setLocalCursor(true);
        HostCursorShapes shapes = new HostCursorShapes(context.getResources(), cursor, pointer, () -> fail("rejected"));
        try {
            cursor.moves = 0;
            // A burst before the UI looper runs must coalesce to one update with the newest coordinates.
            shapes.acceptPosition(true, 10000, 10000);
            shapes.acceptPosition(true, 30000, 40000);
            shapes.acceptPosition(true, 65535, 0);
            ShadowLooper.idleMainLooper();
            assertEquals(1, cursor.moves);
            assertEquals(999f, ReflectionHelpers.<Float>getField(pointer, "cursorX"), 1e-3f);
            assertEquals(0f, ReflectionHelpers.<Float>getField(pointer, "cursorY"), 1e-3f);
        } finally {
            shapes.close();
        }
        // Positions queued after close() are dropped.
        cursor.moves = 0;
        shapes.acceptPosition(true, 0, 65535);
        ShadowLooper.idleMainLooper();
        assertEquals(0, cursor.moves);
        assertEquals(999f, ReflectionHelpers.<Float>getField(pointer, "cursorX"), 1e-3f);
    }
}

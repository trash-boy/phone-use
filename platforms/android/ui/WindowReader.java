package phoneuse;

import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.UiAutomation;
import android.graphics.Rect;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.util.Xml;
import android.view.Display;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.File;
import java.util.List;
import java.util.Timer;
import java.util.TimerTask;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import org.xmlpull.v1.XmlSerializer;

/** A private ADB stream. No listener, UI files, or input commands. */
public final class WindowReader {
    private static final int MAX_BYTES = 8 * 1024 * 1024;
    private static final Timer timer = new Timer(true);
    private static int stage = 10;

    private static TimerTask deadline(long millis) {
        TimerTask task = new TimerTask() {
            @Override public void run() { System.exit(1); }
        };
        timer.schedule(task, millis);
        return task;
    }

    // Android 14 vendor builds can lack the AOSP multi-window serializer.
    // Serialize the actual framework windows straight to a bounded byte array.
    private static final class Tree extends ByteArrayOutputStream {
        final XmlSerializer xml = Xml.newSerializer();
        int nodes;

        @Override public void write(byte[] data, int start, int length) {
            if (length > MAX_BYTES - size()) throw new IllegalStateException();
            super.write(data, start, length);
        }
        @Override public void write(int value) {
            if (size() == MAX_BYTES) throw new IllegalStateException();
            super.write(value);
        }
        void attr(String name, Object value) throws Exception {
            String text = value == null ? "" : value.toString();
            if (text.length() > 16384) throw new IllegalStateException();
            xml.attribute(null, name, text);
        }
        void node(AccessibilityNodeInfo n, int depth) throws Exception {
            if (depth > 80 || ++nodes >= 5000) throw new IllegalStateException();
            Rect bounds = new Rect();
            n.getBoundsInScreen(bounds);
            xml.startTag(null, "node");
            attr("bounds", bounds.toShortString());
            attr("package", n.getPackageName());
            attr("class", n.getClassName());
            attr("resource-id", n.getViewIdResourceName());
            attr("enabled", n.isEnabled());
            attr("visible-to-user", n.isVisibleToUser());
            attr("clickable", n.isClickable());
            attr("focusable", n.isFocusable());
            attr("focused", n.isFocused());
            attr("editable", n.isEditable());
            attr("password", n.isPassword());
            if (!n.isPassword() && !n.isAccessibilityDataSensitive()) {
                attr("text", n.getText());
                attr("content-desc", n.getContentDescription());
                attr("hint", n.getHintText());
            }
            int count = n.getChildCount();
            if (count >= 5000) throw new IllegalStateException();
            for (int i = 0; i < count; i++) {
                AccessibilityNodeInfo child = n.getChild(i);
                if (child == null) throw new IllegalStateException();
                if (child.isVisibleToUser()) node(child, depth + 1);
            }
            xml.endTag(null, "node");
        }
        void window(AccessibilityWindowInfo w) throws Exception {
            if (w.getDisplayId() != Display.DEFAULT_DISPLAY) throw new IllegalStateException();
            Rect bounds = new Rect();
            w.getBoundsInScreen(bounds);
            xml.startTag(null, "window");
            attr("id", w.getId());
            attr("layer", w.getLayer());
            attr("bounds", bounds.toShortString());
            switch (w.getType()) {
                case AccessibilityWindowInfo.TYPE_APPLICATION: attr("type", "TYPE_APPLICATION"); break;
                case AccessibilityWindowInfo.TYPE_SYSTEM: attr("type", "TYPE_SYSTEM"); break;
                case AccessibilityWindowInfo.TYPE_INPUT_METHOD: attr("type", "TYPE_INPUT_METHOD"); break;
                default: attr("type", "OTHER");
            }
            AccessibilityNodeInfo root = w.getRoot();
            if (root != null) {
                xml.startTag(null, "hierarchy");
                node(root, 0);
                xml.endTag(null, "hierarchy");
            }
            xml.endTag(null, "window");
        }
        void collect(UiAutomation ui) throws Exception {
            List<AccessibilityWindowInfo> windows = ui.getWindows();
            if (windows.isEmpty() || windows.size() > 128) throw new IllegalStateException();
            xml.setOutput(this, "UTF-8");
            xml.startTag(null, "displays");
            xml.startTag(null, "display");
            attr("id", Display.DEFAULT_DISPLAY);
            for (AccessibilityWindowInfo w : windows) window(w);
            xml.endTag(null, "display");
            xml.endTag(null, "displays");
            xml.flush();
            if (nodes == 0) throw new IllegalStateException();
        }
    }

    private static Tree collect(UiAutomation ui) throws Exception {
        stage = 22;
        if (!ui.clearCache()) throw new IllegalStateException();
        stage = 23;
        Tree tree = new Tree();
        tree.collect(ui);
        return tree;
    }

    // Only intermediate calculator previews have an independent live video guard
    // and an expected native readout. Wait past service startup events, then
    // veto the early snapshot on any event during collection. Never retain data.
    private static Tree preview(UiAutomation ui, Looper looper) throws Exception {
        ui.waitForIdle(50, 650);
        AtomicBoolean changed = new AtomicBoolean();
        ui.setOnAccessibilityEventListener(new UiAutomation.OnAccessibilityEventListener() {
            @Override public void onAccessibilityEvent(android.view.accessibility.AccessibilityEvent event) {
                changed.set(true);
            }
        });
        try {
            Tree candidate = collect(ui);
            // Keep monitoring until the browser has bound this request's
            // new video frame. Never release a candidate on EOF or bad input.
            if (System.in.read() != 'F') throw new IllegalStateException();
            // Drain callbacks already queued on UiAutomation's callback looper.
            CountDownLatch drained = new CountDownLatch(1);
            boolean posted = new Handler(looper).post(new Runnable() {
                @Override public void run() { drained.countDown(); }
            });
            if (!posted || !drained.await(50, TimeUnit.MILLISECONDS) || changed.get()) return null;
            return candidate;
        } finally {
            ui.setOnAccessibilityEventListener(null);
        }
    }

    private static Tree read(Looper looper, boolean preview) throws Exception {
        stage = 20;
        Object connection = Class.forName("android.app.UiAutomationConnection").getConstructor().newInstance();
        UiAutomation ui = UiAutomation.class.getConstructor(Looper.class,
                Class.forName("android.app.IUiAutomationConnection")).newInstance(looper, connection);
        UiAutomation.class.getMethod("connect", int.class).invoke(ui, UiAutomation.FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES);
        try {
            AccessibilityServiceInfo info = ui.getServiceInfo();
            info.flags &= ~AccessibilityServiceInfo.FLAG_INCLUDE_NOT_IMPORTANT_VIEWS;
            info.flags |= AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS;
            ui.setServiceInfo(info);
            stage = 21;
            if (preview) {
                Tree candidate = preview(ui, looper);
                if (candidate != null) return candidate;
            }
            ui.waitForIdle(150, 650);
            return collect(ui);
        } finally {
            UiAutomation.class.getMethod("disconnect").invoke(ui);
        }
    }

    public static void main(String[] args) {
        try {
            // This is the executable only. Remove it before accepting reads.
            if (args.length != 1 || !args[0].matches("/data/local/tmp/phone-use\\.[A-Za-z0-9]{8}")) {
                throw new IllegalArgumentException();
            }
            File directory = new File(args[0]);
            if (!new File(directory, "ui.dex").delete() || !directory.delete()) throw new IllegalStateException();
            TimerTask timeout = deadline(15000);
            Looper.prepareMainLooper();
            HandlerThread thread = new HandlerThread("phone-use-windows");
            thread.start();
            DataOutputStream out = new DataOutputStream(System.out);
            int request;
            while ((request = System.in.read()) == 'W' || request == 'P') {
                timeout.cancel();
                // Bound time spent waiting on a browser that disappeared
                // with a UI connection open, including the frame handshake.
                timeout = deadline(request == 'P' ? 1500 : 15000);
                Tree tree = read(thread.getLooper(), request == 'P');
                out.writeInt(tree.size());
                tree.writeTo(out);
                out.flush();
                timeout.cancel();
                timeout = deadline(15000);
            }
            System.exit(0);
        } catch (Throwable failure) {
            // Never print XML, package names, or exception messages.
            System.exit(stage);
        }
    }
}

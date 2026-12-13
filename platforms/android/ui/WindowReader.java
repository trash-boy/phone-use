package phoneuse;

import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.UiAutomation;
import android.os.HandlerThread;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.system.Os;
import android.util.SparseArray;
import java.io.DataOutputStream;
import java.io.File;
import java.io.FileDescriptor;
import java.io.RandomAccessFile;
import java.lang.reflect.Method;
import java.util.Timer;
import java.util.TimerTask;

/** Android framework adapter for a single, private ADB stream. No listener or input commands. */
public final class WindowReader {
    private static final int MAX_BYTES = 8 * 1024 * 1024;
    private static final Timer timer = new Timer(true);

    private static TimerTask deadline() {
        TimerTask task = new TimerTask() {
            @Override public void run() { System.exit(1); }
        };
        timer.schedule(task, 15000);
        return task;
    }

    // Let the platform's own uiautomator serialize windows, including IDs, layers and bounds.
    // A fresh connection per request avoids retaining accessibility state between observations.
    private static byte[] read(Looper looper, Method dump, Object displays) throws Exception {
        Object connection = Class.forName("android.app.UiAutomationConnection").getConstructor().newInstance();
        UiAutomation ui = UiAutomation.class.getConstructor(Looper.class,
                Class.forName("android.app.IUiAutomationConnection")).newInstance(looper, connection);
        UiAutomation.class.getMethod("connect", int.class).invoke(ui, UiAutomation.FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES);
        try {
            AccessibilityServiceInfo info = ui.getServiceInfo();
            info.flags &= ~AccessibilityServiceInfo.FLAG_INCLUDE_NOT_IMPORTANT_VIEWS;
            info.flags |= AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS;
            ui.setServiceInfo(info);
            ui.waitForIdle(150, 650);
            if (!ui.clearCache()) throw new IllegalStateException();
            FileDescriptor fd = Os.memfd_create("phone-use-windows", 0);
            try (ParcelFileDescriptor file = ParcelFileDescriptor.dup(fd)) {
                File path = new File("/proc/self/fd/" + file.getFd());
                dump.invoke(null, ui.getWindowsOnAllDisplays(), path, displays);
                try (RandomAccessFile input = new RandomAccessFile(path, "r")) {
                    long size = input.length();
                    if (size <= 0 || size > MAX_BYTES) throw new IllegalStateException();
                    byte[] bytes = new byte[(int) size];
                    input.readFully(bytes);
                    return bytes;
                }
            } finally {
                Os.close(fd);
            }
        } finally {
            UiAutomation.class.getMethod("disconnect").invoke(ui);
        }
    }

    public static void main(String[] args) {
        try {
            // ADB can terminate the parent shell without running its EXIT trap.
            // Remove our mapped bytecode before accepting any reads.
            if (args.length != 1 || !args[0].matches("/data/local/tmp/phone-use\\.[A-Za-z0-9]{8}")) {
                throw new IllegalArgumentException();
            }
            File directory = new File(args[0]);
            if (!new File(directory, "ui.dex").delete() || !directory.delete()) throw new IllegalStateException();
            TimerTask timeout = deadline();
            Looper.prepareMainLooper();
            HandlerThread thread = new HandlerThread("phone-use-windows");
            thread.start();
            Class<?> manager = Class.forName("android.hardware.display.DisplayManagerGlobal");
            Object displays = manager.getMethod("getInstance").invoke(null);
            Method dump = Class.forName("com.android.uiautomator.core.AccessibilityNodeInfoDumper")
                    .getMethod("dumpWindowsToFile", SparseArray.class, File.class, manager);
            DataOutputStream out = new DataOutputStream(System.out);
            while (System.in.read() == 'W') {
                timeout.cancel();
                timeout = deadline();
                byte[] xml = read(thread.getLooper(), dump, displays);
                out.writeInt(xml.length);
                out.write(xml);
                out.flush();
                timeout.cancel();
                timeout = deadline();
            }
            System.exit(0);
        } catch (Throwable failure) {
            // Never print XML, package names, or platform diagnostics on the protocol stream.
            System.exit(1);
        }
    }
}

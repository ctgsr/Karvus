package org.karvus.app;

import android.Manifest;
import android.app.Activity;
import android.app.NativeActivity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.database.Cursor;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.PersistableBundle;
import android.provider.OpenableColumns;
import android.provider.Settings;
import android.view.OrientationEventListener;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.Arrays;

/**
 * The window Karvus draws in, and what only Java can ask Android for. The rest of the app is
 * Rust (src/android.rs), which calls the public methods here from its own thread; the native
 * ones are called from here.
 */
public class KarvusActivity extends NativeActivity {
    static {
        // (NativeActivity loads it too, but the native methods below are only found this way)
        System.loadLibrary("karvus");
    }

    private static final int PICK = 1;
    private static final int MIC = 2;

    private Keyboard keyboard;
    private OrientationEventListener turning;
    private int tilted = -1;

    /** Files chosen with `pick`, copied: their paths, one on each line; or what went wrong. */
    static native void picked(String paths, String error);

    /** Text typed: first `deleted` characters before the cursor go, then `text` comes. */
    static native void typed(String text, int deleted);

    /** Enter (0), or the keyboard was closed (1). */
    static native void key(int which);

    /** The edges of the window that bars, the camera or the keyboard cover, in pixels. */
    static native void insets(int left, int top, int right, int bottom);

    /** The phone is held the other way than the screen shows (1), or no longer (0). */
    static native void tilted(int on);

    /** Another app comes to the front: this one may be ended at any time from now on. */
    static native void leaving();

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View decor = getWindow().getDecorView();
        decor.setOnApplyWindowInsetsListener((v, i) -> {
            if (keyboard == null) {
                report(i);
            }
            return v.onApplyWindowInsets(i);
        });
        hideBars();
        turning = new OrientationEventListener(this) {
            @Override
            public void onOrientationChanged(int degrees) {
                turned(degrees);
            }
        };
    }

    @Override
    protected void onResume() {
        super.onResume();
        turning.enable();
    }

    /**
     * Android's own button for turning the screen is in the navigation bar, which is hidden here:
     * Karvus shows one when the phone is turned and doesn't follow by itself.
     */
    private void turned(int degrees) {
        if (degrees == OrientationEventListener.ORIENTATION_UNKNOWN) {
            return;
        }
        int d = degrees % 180;
        boolean upright = d < 25 || d > 155;
        boolean side = d > 65 && d < 115;
        if ((!upright && !side) || (degrees > 155 && degrees < 205)) {
            return;
        }
        boolean differs = side != wide();
        boolean follows = Settings.System.getInt(getContentResolver(), Settings.System.ACCELEROMETER_ROTATION, 0) == 1;
        if (follows && !differs && getRequestedOrientation() != ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED) {
            // turned by hand before, and now held that way: follow the phone again
            setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED);
        }
        int now = differs && !follows ? 1 : 0;
        if (now != tilted) {
            tilted = now;
            tilted(now);
        }
    }

    private boolean wide() {
        return getResources().getConfiguration().orientation == Configuration.ORIENTATION_LANDSCAPE;
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        super.onWindowFocusChanged(focus);
        if (focus) {
            hideBars();
        }
    }

    @Override
    protected void onPause() {
        turning.disable();
        leaving();
        super.onPause();
    }

    @Override
    public void onBackPressed() {
        // never ends the app: unsaved work stays where it is
        moveTaskToBack(true);
    }

    /** The whole screen is for Karvus; a swipe from an edge shows the bars for a moment. */
    private void hideBars() {
        if (Build.VERSION.SDK_INT >= 30) {
            getWindow().setDecorFitsSystemWindows(false);
            WindowInsetsController c = getWindow().getInsetsController();
            if (c != null) {
                c.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                c.hide(WindowInsets.Type.systemBars());
            }
        } else {
            getWindow().getDecorView().setSystemUiVisibility(View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY | View.SYSTEM_UI_FLAG_FULLSCREEN
                    | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION | View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                    | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
        }
    }

    static void report(WindowInsets i) {
        if (Build.VERSION.SDK_INT >= 30) {
            Insets s = i.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout() | WindowInsets.Type.ime());
            insets(s.left, s.top, s.right, s.bottom);
        } else {
            insets(i.getSystemWindowInsetLeft(), i.getSystemWindowInsetTop(), i.getSystemWindowInsetRight(), i.getSystemWindowInsetBottom());
        }
    }

    // ---- called from Rust

    /** The folder for projects and everything Karvus makes: one other apps and a computer can see. */
    public String folder() {
        File d = new File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOCUMENTS), "Karvus");
        File test = new File(d, ".karvus-test");
        try {
            d.mkdirs();
            new FileOutputStream(test).close();
            return d.getPath();
        } catch (IOException e) {
            // (Android 10, or a phone that doesn't allow it)
            File own = getExternalFilesDir(null);
            return (own != null ? own : getFilesDir()).getPath();
        } finally {
            test.delete();
        }
    }

    public String programs() {
        return getApplicationInfo().nativeLibraryDir;
    }

    public void showKeyboard(boolean on, boolean number) {
        runOnUiThread(() -> {
            if (keyboard != null) {
                keyboard.close();
                keyboard = null;
            }
            if (on) {
                keyboard = new Keyboard(this, number);
                keyboard.show();
            } else {
                getWindow().getDecorView().requestApplyInsets();
                hideBars();
            }
        });
    }

    public void awake(boolean on) {
        runOnUiThread(() -> {
            if (on) {
                getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            } else {
                getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            }
        });
    }

    /** From upright to on its side, or back. */
    public void rotate() {
        runOnUiThread(() -> {
            // (Karvus took its button away with the tap)
            tilted = 0;
            setRequestedOrientation(wide() ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT : ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE);
        });
    }

    public void copy(String text) {
        runOnUiThread(() -> {
            ClipboardManager c = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
            try {
                ClipData d = ClipData.newPlainText("Karvus", text);
                if (text.contains("nsec1") || text.contains("ncryptsec1")) {
                    // (a secret key: not shown in the clipboard's preview, nor kept by it)
                    PersistableBundle b = new PersistableBundle();
                    b.putBoolean("android.content.extra.IS_SENSITIVE", true);
                    d.getDescription().setExtras(b);
                }
                c.setPrimaryClip(d);
            } catch (RuntimeException e) {
                // (too much text for one message to the system)
            }
        });
    }

    public void toBack() {
        runOnUiThread(() -> moveTaskToBack(true));
    }

    /** May Karvus record? Asks when it was never allowed. */
    public boolean microphone() {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            return true;
        }
        runOnUiThread(() -> requestPermissions(new String[] {Manifest.permission.RECORD_AUDIO}, MIC));
        return false;
    }

    public void pick(boolean several) {
        runOnUiThread(() -> {
            Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            i.addCategory(Intent.CATEGORY_OPENABLE);
            i.setType("*/*");
            i.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, several);
            try {
                startActivityForResult(i, PICK);
            } catch (RuntimeException e) {
                picked("", "This phone has no app to choose files with");
            }
        });
    }

    @Override
    protected void onActivityResult(int what, int result, Intent data) {
        super.onActivityResult(what, result, data);
        if (what != PICK) {
            return;
        }
        ArrayList<Uri> all = new ArrayList<>();
        if (result == Activity.RESULT_OK && data != null) {
            ClipData c = data.getClipData();
            if (c != null) {
                for (int i = 0; i < c.getItemCount(); i++) {
                    all.add(c.getItemAt(i).getUri());
                }
            } else if (data.getData() != null) {
                all.add(data.getData());
            }
        }
        new Thread(() -> {
            StringBuilder paths = new StringBuilder();
            String error = "";
            for (Uri u : all) {
                try {
                    paths.append(copy(u).getPath()).append('\n');
                } catch (IOException | RuntimeException e) {
                    error = "Couldn't copy the file: " + e.getMessage();
                }
            }
            picked(paths.toString(), error);
        }).start();
    }

    /** A copy of what is behind `u` in the Imported folder. The same file twice is one copy. */
    private File copy(Uri u) throws IOException {
        String name = null;
        try (Cursor c = getContentResolver().query(u, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                name = c.getString(0);
            }
        }
        name = name == null ? "" : name.replaceAll("[/\\\\:*?\"<>|\\p{Cntrl}]", "_").replaceAll("^\\.+", "").trim();
        if (name.isEmpty()) {
            name = "file";
        }
        File dir = new File(folder(), "Imported");
        dir.mkdirs();
        File part = File.createTempFile(".copy", ".part", dir);
        try {
            // (the answer comes from another app: it must not name files only Karvus can read)
            String from = u.getAuthority();
            if (!ContentResolver.SCHEME_CONTENT.equals(u.getScheme()) || from == null || from.contains(getPackageName())) {
                throw new IOException("it isn't a file from another app");
            }
            try (InputStream in = getContentResolver().openInputStream(u); OutputStream out = new FileOutputStream(part)) {
                if (in == null) {
                    throw new IOException("it can't be opened");
                }
                byte[] b = new byte[1 << 18];
                for (int n; (n = in.read(b)) > 0; ) {
                    out.write(b, 0, n);
                }
            }
            int dot = name.lastIndexOf('.');
            String stem = dot > 0 ? name.substring(0, dot) : name;
            String end = dot > 0 ? name.substring(dot) : "";
            for (int i = 1; ; i++) {
                File to = new File(dir, i == 1 ? name : stem + " " + i + end);
                if (!to.exists()) {
                    if (!part.renameTo(to)) {
                        throw new IOException("it can't be named " + to.getName());
                    }
                    return to;
                }
                if (same(part, to)) {
                    return to;
                }
            }
        } finally {
            part.delete();
        }
    }

    private static boolean same(File a, File b) throws IOException {
        if (a.length() != b.length()) {
            return false;
        }
        try (InputStream x = new FileInputStream(a); InputStream y = new FileInputStream(b)) {
            byte[] p = new byte[1 << 18];
            byte[] q = new byte[1 << 18];
            for (int n; (n = fill(x, p, p.length)) > 0; ) {
                if (fill(y, q, n) != n || !Arrays.equals(p, 0, n, q, 0, n)) {
                    return false;
                }
            }
            return true;
        }
    }

    /** Up to `len` bytes; fewer only at the end. (InputStream.readNBytes came with Android 13.) */
    private static int fill(InputStream in, byte[] b, int len) throws IOException {
        int at = 0;
        for (int n; at < len && (n = in.read(b, at, len - at)) > 0; ) {
            at += n;
        }
        return at;
    }
}

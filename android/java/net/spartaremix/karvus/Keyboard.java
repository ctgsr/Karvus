package net.spartaremix.karvus;

import android.app.Dialog;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.graphics.Color;
import android.graphics.drawable.ColorDrawable;
import android.os.Build;
import android.os.Bundle;
import android.os.SystemClock;
import android.text.InputType;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;

/**
 * The on-screen keyboard. A NativeActivity takes its window's input for itself, so keyboards
 * can't type into it: this is a window of its own over it, clear and letting touches through,
 * that has the keyboard and passes on what is typed.
 */
class Keyboard extends Dialog {
    private final boolean number;
    private boolean closed;
    private boolean shown;
    private long opened = SystemClock.uptimeMillis();

    Keyboard(Context c, boolean number) {
        super(c, android.R.style.Theme_Translucent_NoTitleBar);
        this.number = number;
    }

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        Window w = getWindow();
        w.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
        w.clearFlags(WindowManager.LayoutParams.FLAG_DIM_BEHIND);
        w.addFlags(WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE | WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL);
        int fit = Build.VERSION.SDK_INT >= 30 ? WindowManager.LayoutParams.SOFT_INPUT_ADJUST_NOTHING : WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE;
        w.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE | fit);
        if (Build.VERSION.SDK_INT >= 30) {
            w.setDecorFitsSystemWindows(false);
        }
        Field f = new Field(getContext());
        setContentView(f, new ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        w.setLayout(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT);
        // (from here on: before, the window has nothing in it to ask)
        if (Build.VERSION.SDK_INT >= 30) {
            // (else the clock comes back while typing, and everything moves)
            w.getInsetsController().setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            w.getInsetsController().hide(WindowInsets.Type.systemBars());
        }
        w.getDecorView().setOnApplyWindowInsetsListener((v, i) -> {
            if (!closed) {
                KarvusActivity.report(i);
                if (Build.VERSION.SDK_INT >= 30) {
                    boolean now = i.isVisible(WindowInsets.Type.ime());
                    if (shown && !now) {
                        // put away with the keyboard's own button, or only flickering while it
                        // opens, as it does the second time
                        v.postDelayed(this::hidden, 300);
                    }
                    shown = now;
                }
            }
            return v.onApplyWindowInsets(i);
        });
        f.requestFocus();
    }

    private void hidden() {
        if (closed || shown) {
            return;
        }
        if (SystemClock.uptimeMillis() - opened < 1200) {
            ask();
        } else {
            KarvusActivity.key(1);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean focus) {
        super.onWindowFocusChanged(focus);
        if (focus) {
            opened = SystemClock.uptimeMillis();
            ask();
        }
    }

    private void ask() {
        View f = getCurrentFocus();
        InputMethodManager m = (InputMethodManager) getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (f != null && m != null) {
            m.showSoftInput(f, 0);
        }
    }

    @Override
    public void onBackPressed() {
        KarvusActivity.key(1);
    }

    void close() {
        closed = true;
        // (it could stay up for the window under this one)
        View f = getCurrentFocus();
        InputMethodManager m = (InputMethodManager) getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        if (f != null && m != null) {
            m.hideSoftInputFromWindow(f.getWindowToken(), 0);
        }
        dismiss();
    }

    private class Field extends View {
        Field(Context c) {
            super(c);
            setFocusable(true);
            setFocusableInTouchMode(true);
        }

        @Override
        public boolean onCheckIsTextEditor() {
            return true;
        }

        @Override
        public boolean onKeyDown(int code, KeyEvent e) {
            return hardware(e) || super.onKeyDown(code, e);
        }

        @Override
        public InputConnection onCreateInputConnection(EditorInfo info) {
            // (numbers may be formulas like 3/2 or notes like C5, which most keyboards' number
            // pads can't type: the phone pad is nearest only for plain ones)
            info.inputType = number ? InputType.TYPE_CLASS_NUMBER | InputType.TYPE_NUMBER_FLAG_DECIMAL | InputType.TYPE_NUMBER_FLAG_SIGNED
                    : InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
            // (keys and passwords are typed here too: nothing is to be learned from it)
            info.imeOptions = EditorInfo.IME_ACTION_DONE | EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING | EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_FLAG_NO_EXTRACT_UI;
            return new Connection(this, getContext());
        }
    }

    private static boolean hardware(KeyEvent e) {
        switch (e.getKeyCode()) {
            case KeyEvent.KEYCODE_DEL:
                KarvusActivity.typed("", 1);
                return true;
            case KeyEvent.KEYCODE_ENTER:
            case KeyEvent.KEYCODE_NUMPAD_ENTER:
                KarvusActivity.key(0);
                return true;
            default:
                int c = e.getUnicodeChar();
                if (c <= 0 || (c & android.view.KeyCharacterMap.COMBINING_ACCENT) != 0 || e.isCtrlPressed()) {
                    return false;
                }
                KarvusActivity.typed(new String(Character.toChars(c)), 0);
                return true;
        }
    }

    /** Keeps only what the keyboard is still composing; the text itself is in Karvus. */
    private static class Connection extends BaseInputConnection {
        private String composing = "";

        private final Context context;

        Connection(View v, Context c) {
            super(v, false);
            context = c;
        }

        private void replace(CharSequence with) {
            KarvusActivity.typed(with.toString(), composing.codePointCount(0, composing.length()));
        }

        @Override
        public boolean setComposingText(CharSequence t, int cursor) {
            replace(t);
            composing = t.toString();
            return true;
        }

        @Override
        public boolean commitText(CharSequence t, int cursor) {
            if (t.toString().equals("\n")) {
                KarvusActivity.key(0);
            } else {
                replace(t);
            }
            composing = "";
            return true;
        }

        @Override
        public boolean finishComposingText() {
            composing = "";
            return true;
        }

        @Override
        public boolean setComposingRegion(int from, int to) {
            return false;
        }

        @Override
        public boolean deleteSurroundingText(int before, int after) {
            if (before > 0) {
                KarvusActivity.typed("", before);
            }
            return true;
        }

        @Override
        public boolean deleteSurroundingTextInCodePoints(int before, int after) {
            return deleteSurroundingText(before, after);
        }

        @Override
        public CharSequence getTextBeforeCursor(int n, int flags) {
            return "";
        }

        @Override
        public CharSequence getTextAfterCursor(int n, int flags) {
            return "";
        }

        /** The keyboard's own paste button. */
        @Override
        public boolean performContextMenuAction(int id) {
            if (id != android.R.id.paste && id != android.R.id.pasteAsPlainText) {
                return false;
            }
            ClipboardManager m = (ClipboardManager) context.getSystemService(Context.CLIPBOARD_SERVICE);
            ClipData c = m.getPrimaryClip();
            CharSequence t = c == null || c.getItemCount() == 0 ? null : c.getItemAt(0).coerceToText(context);
            if (t != null) {
                composing = "";
                KarvusActivity.typed(t.toString(), 0);
            }
            return true;
        }

        @Override
        public boolean performEditorAction(int action) {
            KarvusActivity.key(0);
            return true;
        }

        @Override
        public boolean sendKeyEvent(KeyEvent e) {
            return e.getAction() != KeyEvent.ACTION_DOWN || hardware(e);
        }
    }
}

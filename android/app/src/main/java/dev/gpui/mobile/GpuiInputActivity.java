package dev.gpui.mobile;

import android.app.NativeActivity;
import android.content.pm.PackageManager;
import android.graphics.Rect;
import android.os.Build;
import android.os.Bundle;
import android.text.Editable;
import android.text.InputType;
import android.text.Selection;
import android.text.TextWatcher;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputConnectionWrapper;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;

/** NativeActivity with a UI-thread InputConnection for multistage IMEs. */
public class GpuiInputActivity extends NativeActivity {
    private InputProxy input;

    /**
     * Whether the IME currently covers this window, as measured by the last
     * layout pass. Back presses consult this: while it is true a Back press
     * dismisses the IME and nothing else, matching every other Android app
     * (and the rotated Back button the system shows in 3-button navigation).
     *
     * Written on the UI thread, read by the native event loop through
     * {@link #nativeImeVisible(boolean)}, hence {@code volatile}.
     */
    private volatile boolean imeVisible;

    @Override protected void onCreate(Bundle state) {
        // NativeActivity's dlopen alone does not register JNI native methods.
        try {
            String library = getPackageManager().getActivityInfo(getComponentName(),
                    PackageManager.GET_META_DATA).metaData.getString("android.app.lib_name");
            if (library != null) System.loadLibrary(library);
        } catch (PackageManager.NameNotFoundException error) {
            throw new IllegalStateException(error);
        }
        super.onCreate(state);

        // The window uses FLAG_FULLSCREEN (Theme.NoTitleBar.Fullscreen), so the
        // platform cannot resize it for the IME; `adjustResize` used to fall
        // back to panning the whole surface, which pushed the top bar off
        // screen. The activity opts out with `adjustNothing` and measures the
        // covered area itself, so only the chat list and the input row move.
        View decor = getWindow().getDecorView();
        decor.getViewTreeObserver().addOnGlobalLayoutListener(this::publishKeyboardHeight);
        decor.post(this::publishKeyboardHeight);
    }

    /**
     * Reports the IME height in dp to the native layer and whether the IME is
     * visible at all.
     *
     * The visibility is measured from the real window insets rather than from
     * the height heuristic: should a vendor build still resize the window, the
     * decor is already shorter than the display and the IME does not overlap
     * the surface, so the reported height is 0 and the UI must not shrink
     * twice — yet Back still has to know the IME is showing.
     */
    private void publishKeyboardHeight() {
        View decor = getWindow().getDecorView();
        if (decor == null) return;

        int fullHeight = getResources().getDisplayMetrics().heightPixels;
        // The height heuristic only applies while the decor still spans the
        // display: if `adjustResize` already shrank it, the IME does not
        // overlap the surface and the UI must not shrink a second time.
        boolean fullWindow = fullHeight <= 0 || decor.getHeight() >= fullHeight * 0.85f;
        int keyboard = 0;
        boolean imeVisible = false;
        boolean insetsKnown = false;

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            WindowInsets insets = decor.getRootWindowInsets();
            if (insets != null) {
                insetsKnown = true;
                // Visibility is independent of the resize: even when the decor
                // is already short, Back still has to know the IME is showing.
                imeVisible = insets.isVisible(WindowInsets.Type.ime());
                if (fullWindow) {
                    keyboard = insets.getInsets(WindowInsets.Type.ime()).bottom;
                }
            }
        }
        if (keyboard == 0 && fullWindow) {
            Rect visible = new Rect();
            decor.getWindowVisibleDisplayFrame(visible);
            int covered = decor.getHeight() - visible.bottom;
            // Ignore the navigation bar / gesture area.
            if (covered > decor.getHeight() * 0.15f) {
                keyboard = covered;
                // Before Android 11 there is no WindowInsets.Type.ime(), and
                // even on newer versions the root insets can be missing on the
                // very first layout: the covered area is the fallback signal.
                if (!insetsKnown) imeVisible = true;
            }
        }

        this.imeVisible = imeVisible;
        float density = getResources().getDisplayMetrics().density;
        float heightDp = density > 0f ? keyboard / density : 0f;
        try {
            nativeImeVisible(imeVisible);
        } catch (UnsatisfiedLinkError ignored) {
            // The native side may not be loaded yet; the next layout retries.
        }
        try {
            nativeKeyboardHeight(heightDp);
        } catch (UnsatisfiedLinkError ignored) {
            // The native side may not be loaded yet; the next layout retries.
        }
    }

    public void gpuiShowKeyboard(int keyboardType, long session) {
        runOnUiThread(() -> {
            if (input == null) {
                input = new InputProxy();
                input.setAlpha(0f);
                input.setPadding(0, 0, 0, 0);
                addContentView(input, new ViewGroup.LayoutParams(1, 1));
            }
            input.reset(session);
            int type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE;
            switch (keyboardType) {
                case 1: type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS; break;
                case 2: type = InputType.TYPE_CLASS_PHONE; break;
                case 3: type = InputType.TYPE_CLASS_NUMBER; break;
                case 4: type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI; break;
                case 5: type = InputType.TYPE_CLASS_NUMBER | InputType.TYPE_NUMBER_FLAG_DECIMAL; break;
            }
            input.setInputType(type);
            input.setImeOptions(EditorInfo.IME_FLAG_NO_EXTRACT_UI);
            input.requestFocus();
            InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
            imm.restartInput(input);
            if (imm.showSoftInput(input, InputMethodManager.SHOW_IMPLICIT)) {
                // Treat the IME as visible from the moment it is requested, so
                // a Back press during the show animation also only dismisses
                // the keyboard. The next layout pass confirms or clears it.
                imeVisible = true;
                try {
                    nativeImeVisible(true);
                } catch (UnsatisfiedLinkError ignored) {
                    // Native side not loaded yet.
                }
            }
        });
    }

    public void gpuiHideKeyboard(long session) {
        runOnUiThread(() -> {
            // The app asked for the keyboard to go away, so stop treating the
            // next Back press as an IME press at once, even before the layout
            // pass reports the new insets.
            imeVisible = false;
            try {
                nativeImeVisible(false);
            } catch (UnsatisfiedLinkError ignored) {
                // Native side not loaded yet.
            }
            if (input == null) return;
            input.reset(session);
            InputMethodManager imm = (InputMethodManager) getSystemService(INPUT_METHOD_SERVICE);
            imm.hideSoftInputFromWindow(input.getWindowToken(), 0);
            input.clearFocus();
        });
    }

    public void gpuiResetComposition(long session) {
        runOnUiThread(() -> {
            if (input == null) return;
            input.reset(session);
            ((InputMethodManager) getSystemService(INPUT_METHOD_SERVICE)).restartInput(input);
        });
    }

    private final class InputProxy extends EditText {
        private long session;
        private int depth;
        private boolean marked;
        /** A Back press that was spent hiding the IME; its key-up is ours too. */
        private boolean consumedBack;

        InputProxy() {
            super(GpuiInputActivity.this);
            addTextChangedListener(new TextWatcher() {
                public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
                public void onTextChanged(CharSequence s, int start, int before, int count) {}
                public void afterTextChanged(Editable text) {
                    // Hardware keyboards edit the widget directly, outside its
                    // InputConnection. IME mutations are batched by depth below.
                    if (depth == 0) { depth++; endEdit(); }
                }
            });
        }

        @Override public boolean onKeyDown(int code, KeyEvent event) {
            if (code == KeyEvent.KEYCODE_DEL && getText().length() == 0 && !marked) {
                nativeIme(session, 3, "", 1, 0);
                return true;
            }
            return super.onKeyDown(code, event);
        }

        void reset(long nextSession) {
            depth++;
            getText().clear();
            marked = false;
            consumedBack = false;
            session = nextSession;
            depth = 0;
        }

        private void endEdit() {
            if (--depth != 0) return;
            Editable text = getText();
            boolean composing = BaseInputConnection.getComposingSpanStart(text) >= 0;
            if (composing || marked || text.length() > 0) {
                nativeIme(session, composing ? 0 : 1, text.toString(),
                        Math.max(0, Selection.getSelectionStart(text)),
                        Math.max(0, Selection.getSelectionEnd(text)));
                marked = composing;
                if (!composing) {
                    depth++;
                    text.clear();
                    depth--;
                }
            }
        }

        @Override public boolean onKeyPreIme(int code, KeyEvent event) {
            if (code == KeyEvent.KEYCODE_BACK) {
                if (consumedBack) {
                    if (event.getAction() == KeyEvent.ACTION_UP) consumedBack = false;
                    return true;
                }
                if (imeVisible && event.getAction() == KeyEvent.ACTION_DOWN) {
                    // Back while the IME is up dismisses the IME and nothing
                    // else. NativeActivity normally takes the window's input
                    // queue, so the native handler in jni.rs covers the real
                    // path; keep this view-level hook consistent for hosts
                    // that do route keys through the view hierarchy.
                    gpuiHideKeyboard(session);
                    consumedBack = true;
                    return true;
                }
            }
            return super.onKeyPreIme(code, event);
        }

        @Override public InputConnection onCreateInputConnection(EditorInfo info) {
            InputConnection connection = super.onCreateInputConnection(info);
            if (connection == null) return null;
            final long connectionSession = session;
            return new InputConnectionWrapper(connection, false) {
                @Override public boolean beginBatchEdit() {
                    if (connectionSession != session) return false;
                    depth++;
                    return super.beginBatchEdit();
                }
                @Override public boolean endBatchEdit() {
                    if (connectionSession != session) return false;
                    boolean result = super.endBatchEdit();
                    if (depth > 0) endEdit();
                    return result;
                }
                @Override public boolean setComposingText(CharSequence text, int cursor) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.setComposingText(text, cursor); }
                    finally { endEdit(); }
                }
                @Override public boolean setComposingRegion(int start, int end) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.setComposingRegion(start, end); }
                    finally { endEdit(); }
                }
                @Override public boolean finishComposingText() {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.finishComposingText(); }
                    finally { endEdit(); }
                }
                @Override public boolean commitText(CharSequence text, int cursor) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.commitText(text, cursor); }
                    finally { endEdit(); }
                }
                @Override public boolean setSelection(int start, int end) {
                    if (connectionSession != session) return false;
                    depth++;
                    try { return super.setSelection(start, end); }
                    finally { endEdit(); }
                }
                @Override public boolean deleteSurroundingText(int before, int after) {
                    if (connectionSession != session) return false;
                    if (getText().length() == 0 && !marked) {
                        nativeIme(session, 2, "", before, after);
                        return true;
                    }
                    depth++;
                    try { return super.deleteSurroundingText(before, after); }
                    finally { endEdit(); }
                }
                @Override public boolean deleteSurroundingTextInCodePoints(int before, int after) {
                    if (connectionSession != session) return false;
                    if (getText().length() == 0 && !marked) {
                        nativeIme(session, 3, "", before, after);
                        return true;
                    }
                    depth++;
                    try { return super.deleteSurroundingTextInCodePoints(before, after); }
                    finally { endEdit(); }
                }
                @Override public boolean sendKeyEvent(KeyEvent event) {
                    if (connectionSession != session) return false;
                    if (event.getKeyCode() == KeyEvent.KEYCODE_DEL) {
                        if (event.getAction() == KeyEvent.ACTION_DOWN) deleteSurroundingText(1, 0);
                        return true;
                    }
                    if (event.getKeyCode() == KeyEvent.KEYCODE_ENTER) {
                        if (event.getAction() == KeyEvent.ACTION_DOWN) commitText("\n", 1);
                        return true;
                    }
                    return super.sendKeyEvent(event);
                }
                @Override public boolean performEditorAction(int action) {
                    if (connectionSession != session) return false;
                    if (action == EditorInfo.IME_ACTION_DONE) {
                        finishComposingText();
                        nativeIme(session, 4, "", 0, 0);
                        return true;
                    }
                    return commitText("\n", 1);
                }
            };
        }
    }

    private static native void nativeIme(long session, int kind, String text, int start, int end);

    private static native void nativeImeVisible(boolean visible);

    private static native void nativeKeyboardHeight(float heightDp);
}

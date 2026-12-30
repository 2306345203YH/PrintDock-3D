package cn.printdock.mobile;

import android.animation.ObjectAnimator;
import android.animation.PropertyValuesHolder;
import android.animation.StateListAnimator;
import android.animation.ValueAnimator;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.content.res.ColorStateList;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.net.Uri;
import android.os.Bundle;
import android.view.*;
import android.widget.*;

import java.io.*;
import java.util.concurrent.*;
import java.util.function.Consumer;

abstract class Screen extends Activity {
    static final int BLUE = 0xff205ce1,
            INK = 0xff121c30,
            MUTED = 0xff53647d,
            LINE = 0xffdbe3ef,
            SOFT = 0xffeef4ff,
            WHITE = Color.WHITE;
    static final int FILL = -1, WRAP = -2, SAVE = 31, PICK = 32;
    final ExecutorService worker = Executors.newSingleThreadExecutor();
    LinearLayout root;

    private AlertDialog working;
    private File pendingSave;

    boolean busy() {
        return working != null;
    }

    @Override
    protected void onCreate(Bundle bundle) {
        super.onCreate(bundle);
        root = column();
        root.setBackgroundColor(WHITE);
        root.setOnApplyWindowInsetsListener(
                (v, i) -> {
                    v.setPadding(
                            i.getSystemWindowInsetLeft(),
                            i.getSystemWindowInsetTop(),
                            i.getSystemWindowInsetRight(),
                            i.getSystemWindowInsetBottom());
                    return i.consumeSystemWindowInsets();
                });
        setContentView(root);
        if (android.os.Build.VERSION.SDK_INT >= 33)
            getOnBackInvokedDispatcher()
                    .registerOnBackInvokedCallback(
                            android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, this::back);
    }

    int dp(float n) {
        return Math.round(n * getResources().getDisplayMetrics().density);
    }

    LinearLayout column() {
        LinearLayout l = new LinearLayout(this);
        l.setOrientation(LinearLayout.VERTICAL);
        return l;
    }

    LinearLayout row() {
        LinearLayout l = new LinearLayout(this);
        l.setGravity(Gravity.CENTER_VERTICAL);
        return l;
    }

    void space(LinearLayout l, int height) {
        l.addView(new Space(this), FILL, dp(height));
    }

    void grow(LinearLayout l, View v) {
        l.addView(
                v,
                l.getOrientation() == LinearLayout.VERTICAL
                        ? new LinearLayout.LayoutParams(FILL, 0, 1)
                        : new LinearLayout.LayoutParams(0, WRAP, 1));
    }

    GradientDrawable surface(int color, int stroke, int radius) {
        GradientDrawable g = new GradientDrawable();
        g.setColor(color);
        g.setCornerRadius(dp(radius));
        if (stroke != 0) g.setStroke(dp(1), stroke);
        return g;
    }

    TextView label(String text, int sp, int color, boolean bold) {
        TextView v = new TextView(this);
        v.setText(text);
        v.setTextSize(sp);
        v.setTextColor(color);
        v.setIncludeFontPadding(false);
        v.setLineSpacing(dp(3), 1);
        if (bold) v.setTypeface(Typeface.DEFAULT, Typeface.BOLD);
        return v;
    }

    void clickable(View v, int color, int stroke, int radius, View.OnClickListener action) {
        v.setBackground(
                new RippleDrawable(
                        ColorStateList.valueOf(0x242060df), surface(color, stroke, radius), null));
        v.setMinimumHeight(dp(46));
        v.setMinimumWidth(dp(46));
        v.setOnClickListener(action);
        v.setFocusable(true);
        StateListAnimator animator = new StateListAnimator();
        animator.addState(new int[] {android.R.attr.state_pressed}, scale(v, .975f));
        animator.addState(new int[0], scale(v, 1f));
        v.setStateListAnimator(animator);
    }

    private ObjectAnimator scale(View view, float value) {
        return ObjectAnimator.ofPropertyValuesHolder(
                        view,
                        PropertyValuesHolder.ofFloat(View.SCALE_X, value),
                        PropertyValuesHolder.ofFloat(View.SCALE_Y, value))
                .setDuration(115);
    }

    TextView button(String name, boolean primary, View.OnClickListener action) {
        TextView v = label(name, 15, primary ? WHITE : BLUE, true);
        v.setGravity(Gravity.CENTER);
        v.setPadding(dp(10), dp(11), dp(10), dp(11));
        clickable(v, primary ? BLUE : WHITE, primary ? 0 : LINE, 13, action);
        return v;
    }

    EditText field(String hint, int input) {
        EditText e = new EditText(this);
        e.setTextSize(16);
        e.setTextColor(INK);
        e.setHintTextColor(0xff77859c);
        e.setHint(hint);
        e.setSingleLine(true);
        e.setInputType(input);
        e.setMinHeight(dp(52));
        e.setBackground(surface(0xfff8fafd, LINE, 12));
        e.setPadding(dp(15), dp(11), dp(15), dp(11));
        return e;
    }

    void appear(View v) {
        if (!ValueAnimator.areAnimatorsEnabled()) return;
        v.setTranslationY(dp(6));
        v.setAlpha(0);
        v.animate().alpha(1).translationY(0).setDuration(175).start();
    }

    void notifyUser(String message) {
        Toast.makeText(this, message, Toast.LENGTH_LONG).show();
    }

    void error(String reason) {
        if (!isDestroyed() && !isFinishing())
            new AlertDialog.Builder(this)
                    .setTitle("未能完成")
                    .setMessage(reason)
                    .setPositiveButton("知道了", null)
                    .show();
    }

    interface Work<T> {
        T run() throws Exception;
    }

    <T> void task(String text, Work<T> job, Consumer<T> done) {
        if (busy()) {
            notifyUser("请等待当前操作完成");
            return;
        }
        LinearLayout panel = row();
        panel.setPadding(dp(22), dp(25), dp(22), dp(25));
        panel.addView(new ProgressBar(this), dp(30), dp(30));
        TextView msg = label(text, 15, INK, true);
        msg.setPadding(dp(15), 0, 0, 0);
        grow(panel, msg);
        working = new AlertDialog.Builder(this).setView(panel).setCancelable(false).show();
        worker.execute(
                () -> {
                    try {
                        T value = job.run();
                        runOnUiThread(
                                () -> {
                                    if (finishWork()) {
                                        try {
                                            done.accept(value);
                                        } catch (IllegalArgumentException invalid) {
                                            error(invalid.getMessage());
                                        }
                                    }
                                });
                    } catch (Exception e) {
                        String reason = Files.message(e);
                        runOnUiThread(
                                () -> {
                                    if (finishWork()) error(reason);
                                });
                    }
                });
    }

    boolean finishWork() {
        if (working != null) working.dismiss();
        working = null;
        return !isDestroyed() && !isFinishing();
    }

    void save(File file, String name) {
        pendingSave = file;
        startActivityForResult(
                new Intent(Intent.ACTION_CREATE_DOCUMENT)
                        .addCategory(Intent.CATEGORY_OPENABLE)
                        .setType("application/octet-stream")
                        .putExtra(Intent.EXTRA_TITLE, name),
                SAVE);
    }

    void pick() {
        startActivityForResult(
                new Intent(Intent.ACTION_OPEN_DOCUMENT)
                        .addCategory(Intent.CATEGORY_OPENABLE)
                        .setType("*/*"),
                PICK);
    }

    @Override
    protected void onActivityResult(int code, int result, Intent data) {
        super.onActivityResult(code, result, data);
        if (code == SAVE && pendingSave != null) {
            File f = pendingSave;
            pendingSave = null;
            if (result != RESULT_OK || data == null || data.getData() == null) {
                f.delete();
                return;
            }
            Uri dest = data.getData();
            task(
                    "正在保存到手机",
                    () -> {
                        try (InputStream in = new FileInputStream(f);
                                OutputStream out =
                                        getContentResolver().openOutputStream(dest, "w")) {
                            if (out == null) throw new IOException("无法写入此位置");
                            Files.copy(in, out, 512L << 20);
                        } finally {
                            f.delete();
                        }
                        return true;
                    },
                    ok -> notifyUser("已保存到手机"));
        }
    }

    void back() {
        finish();
    }

    @Override
    public boolean onKeyUp(int code, KeyEvent event) {
        if (android.os.Build.VERSION.SDK_INT < 33
                && code == KeyEvent.KEYCODE_BACK
                && !event.isCanceled()) {
            back();
            return true;
        }
        return super.onKeyUp(code, event);
    }

    @Override
    protected void onDestroy() {
        worker.shutdownNow();
        if (working != null) working.dismiss();

        super.onDestroy();
    }
}

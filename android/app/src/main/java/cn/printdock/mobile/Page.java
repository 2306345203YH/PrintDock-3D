package cn.printdock.mobile;

import static cn.printdock.mobile.Screen.*;

import android.app.AlertDialog;
import android.graphics.*;
import android.graphics.drawable.Drawable;
import android.text.*;
import android.view.*;
import android.widget.*;

import java.util.*;
import java.util.function.Consumer;

abstract class Page {
    final MainActivity a;
    final Dock api;
    final LinearLayout layout, bar, body, foot;
    final ScrollView scroll;
    final String title;
    final int tab;
    final boolean top;
    static final int BG = 0xfff4f7fb, GREEN = 0xff07765b, RED = 0xffba313d, AMBER = 0xff925300;
    private long request;
    private boolean visible;

    Page(MainActivity a, String title, int tab, boolean top) {
        this.a = a;
        this.api = a.api;
        this.title = title;
        this.tab = tab;
        this.top = top;
        layout = a.column();
        layout.setBackgroundColor(BG);
        bar = a.row();
        bar.setBackgroundColor(WHITE);
        pad(bar, top ? 18 : 5, 7);
        if (!top) {
            ImageView back = icon(R.drawable.ic_chevron_right, "返回", INK, () -> a.back());
            back.setRotation(180);
            bar.addView(back);
        }
        TextView heading = text(title, top ? 23 : 18, INK, true);
        heading.setSingleLine();
        heading.setEllipsize(TextUtils.TruncateAt.END);
        a.grow(bar, heading);
        layout.addView(bar, FILL, dp(62));
        layout.addView(line(), FILL, dp(1));
        scroll = new ScrollView(a);
        scroll.setClipToPadding(false);
        body = a.column();
        pad(body, 16, 14);
        scroll.addView(body, FILL, WRAP);
        a.grow(layout, scroll);
        foot = a.column();
        foot.setBackgroundColor(WHITE);
        layout.addView(foot, FILL, WRAP);
    }

    void activated() {}

    void paused() {}

    void dispose() {}

    final void start() {
        visible = true;
        activated();
    }

    final void stop() {
        visible = false;
        request++;
        paused();
    }

    final boolean active() {
        return visible && a.current() == this && api == a.api && !a.isDestroyed();
    }

    <T> void fetch(Screen.Work<T> work, Consumer<T> done, Consumer<String> failure) {
        long stamp = ++request;
        a.io.execute(
                () -> {
                    try {
                        T data = work.run();
                        a.runOnUiThread(
                                () -> {
                                    if (!active() || request != stamp) return;
                                    try {
                                        done.accept(data);
                                    } catch (IllegalArgumentException bad) {
                                        failure.accept(bad.getMessage());
                                    }
                                });
                    } catch (Exception e) {
                        a.runOnUiThread(
                                () -> {
                                    if (active() && request == stamp)
                                        failure.accept(Files.message(e));
                                });
                    }
                });
    }

    void delayed(Runnable action, long millis) {
        long stamp = request;
        layout.postDelayed(
                () -> {
                    if (active() && stamp == request) action.run();
                },
                millis);
    }

    void loading(String tip) {
        body.removeAllViews();
        LinearLayout box = card();
        LinearLayout row = a.row();
        row.addView(new ProgressBar(a), dp(24), dp(24));
        gap(row, 12);
        a.grow(row, text(tip, 15, MUTED, false));
        box.addView(row);
    }

    void failed(String reason, Runnable retry) {
        body.removeAllViews();
        foot.removeAllViews();
        LinearLayout card = card();
        desc(card, reason);
        action(card, "重试", false, retry);
    }

    int dp(float value) {
        return a.dp(value);
    }

    void pad(View v, int x, int y) {
        v.setPadding(dp(x), dp(y), dp(x), dp(y));
    }

    void gap(LinearLayout row, int n) {
        row.addView(new Space(a), dp(n), 1);
    }

    View line() {
        View v = new View(a);
        v.setBackgroundColor(LINE);
        return v;
    }

    TextView text(String title, int sp, int color, boolean bold) {
        return a.label(title, sp, color, bold);
    }

    TextView small(String s) {
        return text(s, 13, MUTED, false);
    }

    TextView label(LinearLayout root, String s) {
        TextView t = text(s, 15, INK, true);
        root.addView(t);
        return t;
    }

    void desc(LinearLayout l, String s) {
        if (s == null || s.isEmpty()) return;
        if (l.getChildCount() > 0) a.space(l, 7);
        l.addView(small(s));
    }

    void section(String s) {
        TextView t = text(s, 17, INK, true);
        pad(t, 2, 11);
        body.addView(t);
    }

    LinearLayout card() {
        return card(body);
    }

    LinearLayout card(LinearLayout parent) {
        LinearLayout b = a.column();
        pad(b, 15, 15);
        b.setBackground(a.surface(WHITE, LINE, 17));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(FILL, WRAP);
        lp.bottomMargin = dp(12);
        parent.addView(b, lp);
        return b;
    }

    TextView badge(String s, int color) {
        TextView b = text(s, 12, color, true);
        b.setGravity(Gravity.CENTER);
        pad(b, 9, 5);
        b.setBackground(a.surface((color & 0xffffff) | 0x13000000, 0, 9));
        return b;
    }

    ImageView icon(int res, String description, int color, Runnable tap) {
        ImageView i = new ImageView(a);
        i.setImageResource(res);
        i.setColorFilter(color);
        i.setContentDescription(description);
        i.setScaleType(ImageView.ScaleType.CENTER);
        if (tap != null) a.clickable(i, Color.TRANSPARENT, 0, 13, v -> tap.run());
        i.setLayoutParams(new LinearLayout.LayoutParams(dp(46), dp(46)));
        return i;
    }

    void iconText(TextView v, int res, int color, int size, boolean top) {
        Drawable icon = a.getDrawable(res).mutate();
        icon.setTint(color);
        icon.setBounds(0, 0, dp(size), dp(size));
        v.setCompoundDrawablePadding(dp(top ? 4 : 6));
        v.setCompoundDrawables(top ? null : icon, top ? icon : null, null, null);
    }

    void tool(int res, String description, Runnable action) {
        bar.addView(icon(res, description, BLUE, action));
    }

    TextView btn(String s, boolean primary, Runnable tap) {
        return a.button(s, primary, v -> tap.run());
    }

    TextView action(LinearLayout parent, String label, boolean primary, Runnable tap) {
        if (parent.getChildCount() > 0) a.space(parent, 10);
        TextView b = btn(label, primary, tap);
        parent.addView(b, FILL, WRAP);
        return b;
    }

    TextView pair(LinearLayout l, String left, Runnable first, String right, Runnable second) {
        if (l.getChildCount() > 0) a.space(l, 12);
        LinearLayout row = a.row();
        l.addView(row);
        a.grow(row, btn(left, false, first));
        gap(row, 10);
        TextView b = btn(right, true, second);
        a.grow(row, b);
        return b;
    }

    void footer() {
        foot.removeAllViews();
        pad(foot, 16, 11);
    }

    TextView link(LinearLayout l, int res, String name, String subtitle, Runnable tap) {
        LinearLayout row = a.row();
        row.addView(icon(res, name, BLUE, null));
        LinearLayout title = a.column();
        TextView h = label(title, name);
        if (subtitle != null) desc(title, subtitle);
        a.grow(row, title);
        row.addView(icon(R.drawable.ic_chevron_right, "打开", MUTED, null), dp(28), dp(42));
        a.clickable(row, WHITE, 0, 12, v -> tap.run());
        pad(row, 0, 8);
        l.addView(row);
        return h;
    }

    EditText input(LinearLayout block, String title, String hint, int type) {
        if (block.getChildCount() > 0) a.space(block, 11);
        label(block, title);
        a.space(block, 7);
        EditText e = a.field(hint, type);
        block.addView(e);
        return e;
    }

    EditText password(LinearLayout block, String title, String hint) {
        EditText e =
                input(
                        block,
                        title,
                        hint,
                        InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        e.setSaveEnabled(false);
        e.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
        return e;
    }

    String value(EditText e) {
        return e.getText().toString().trim();
    }

    CheckBox check(LinearLayout parent, String s) {
        CheckBox box = new CheckBox(a);
        box.setText(s);
        box.setPadding(dp(6), dp(6), 0, dp(6));
        box.setMinHeight(dp(48));
        box.setTextSize(14);
        box.setTextColor(INK);
        parent.addView(box);
        return box;
    }

    void confirm(String title, String message, String yes, Runnable run) {
        new AlertDialog.Builder(a)
                .setTitle(title)
                .setMessage(message)
                .setNegativeButton("取消", null)
                .setPositiveButton(
                        yes,
                        (d, i) -> {
                            if (active() && !a.busy()) run.run();
                        })
                .show();
    }

    void choose(String title, List<String> choices, Consumer<Integer> selected) {
        if (choices.isEmpty()) {
            a.notifyUser("没有可选项");
            return;
        }
        new AlertDialog.Builder(a)
                .setTitle(title)
                .setItems(
                        choices.toArray(new String[0]),
                        (d, i) -> {
                            if (active()) selected.accept(i);
                        })
                .setNegativeButton("取消", null)
                .show();
    }

    TextView choice(LinearLayout parent, String title, String selected, Runnable choose) {
        if (parent.getChildCount() > 0) a.space(parent, 12);
        label(parent, title);
        a.space(parent, 6);
        TextView t = btn(selected, false, choose);
        t.setGravity(Gravity.START | Gravity.CENTER_VERTICAL);
        Drawable arrow = a.getDrawable(R.drawable.ic_chevron_right).mutate();
        arrow.setTint(MUTED);
        t.setCompoundDrawablesWithIntrinsicBounds(null, null, arrow, null);
        parent.addView(t, FILL, WRAP);
        return t;
    }

    void notice(String text) {
        if (text == null || text.isEmpty()) return;
        TextView n = text(text, 14, AMBER, false);
        n.setBackground(a.surface(0xfffff5e5, 0, 12));
        pad(n, 12, 11);
        body.addView(n);
        a.space(body, 12);
    }

    void export(String path) {
        a.task("正在下载文件", () -> api.download(a, path), f -> a.save(f.file, f.name));
    }

    void downloadRow(LinearLayout l, String name, String path) {
        link(l, R.drawable.ic_download, name, null, () -> export(path));
    }

    void preview(String path, String label) {
        a.open(new PreviewPage(a, tab, path, label, null));
    }

    void clear() {
        body.removeAllViews();
        foot.removeAllViews();
        pad(foot, 0, 0);
    }

    void change(EditText e, Consumer<String> after) {
        e.addTextChangedListener(
                new TextWatcher() {
                    public void onTextChanged(CharSequence s, int start, int before, int count) {}

                    public void beforeTextChanged(
                            CharSequence s, int start, int count, int after) {}

                    public void afterTextChanged(Editable s) {
                        after.accept(s.toString());
                    }
                });
    }

    void reveal() {
        a.appear(body);
    }

    int tint(String state) {
        return switch (state) {
            case "ready", "已完成", "clear", "已切片" -> GREEN;
            case "busy", "打印中", "checking", "running" -> BLUE;
            case "offline", "manual" -> MUTED;
            case "occupied", "打印失败", "发送失败", "present" -> RED;
            default -> AMBER;
        };
    }
}

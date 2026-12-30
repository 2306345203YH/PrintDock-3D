package cn.printdock.mobile;

import android.app.AlertDialog;
import android.content.*;
import android.graphics.*;
import android.net.Uri;
import android.os.Bundle;
import android.text.InputType;
import android.view.*;
import android.view.inputmethod.*;
import android.widget.*;

import org.json.JSONObject;

import java.io.*;
import java.security.GeneralSecurityException;
import java.util.*;
import java.util.concurrent.*;
import java.util.function.Consumer;
import java.util.zip.*;

public final class MainActivity extends Screen {
    private static final int CATALOG = 50;
    final ExecutorService io = Executors.newFixedThreadPool(3);
    Dock api;
    JSONObject dashboard, library;
    private final Deque<Page> pages = new ArrayDeque<>();
    private Vault vault;
    private TextView loginStatus;
    private Files.Model pending;
    private Consumer<Uri> onPick;
    private boolean visible;
    private LinearLayout content;
    private final android.util.LruCache<String, Bitmap> thumbnails =
            new android.util.LruCache<>(16 << 20) {
                @Override
                protected int sizeOf(String key, Bitmap value) {
                    return value.getByteCount();
                }
            };

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        vault = new Vault(this);
        File[] old =
                getCacheDir().listFiles((dir, n) -> n.startsWith("dock-") && n.endsWith(".part"));
        if (old != null)
            for (File f : old)
                if (System.currentTimeMillis() - f.lastModified() > 86400000) f.delete();
        login();
        try {
            String password = vault.read();
            if (password != null) {
                connect(vault.server(), password, true);
                return;
            }
        } catch (GeneralSecurityException | IOException | IllegalArgumentException bad) {
            vault.clear();
            loginStatus.setText("已保存的登录已失效，请重新输入密码。");
        }
        shared(getIntent());
    }

    private void login() {
        root.removeAllViews();
        ScrollView scroll = new ScrollView(this);
        scroll.setFillViewport(true);
        LinearLayout layout = column();
        layout.setGravity(Gravity.CENTER);
        layout.setPadding(dp(24), dp(30), dp(24), dp(30));
        LinearLayout body = column();
        ImageView mark = new ImageView(this);
        mark.setImageResource(R.drawable.mark);
        mark.setBackground(surface(BLUE, 0, 17));
        body.addView(mark, dp(58), dp(58));
        space(body, 20);
        body.addView(label("PrintDock", 32, INK, true));
        space(body, 7);
        body.addView(label("连接你的打印工作台", 17, MUTED, false));
        space(body, 26);
        body.addView(label("服务器地址", 14, INK, true));
        space(body, 8);
        EditText address =
                field(
                        "输入服务器 IP 或 HTTPS 网址",
                        InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        address.setText(vault.server());
        address.setSelectAllOnFocus(true);
        body.addView(address);
        space(body, 17);
        LinearLayout row = row();
        grow(row, label("网页登录密码", 14, INK, true));
        row.addView(label("operator", 14, BLUE, true));
        body.addView(row);
        space(body, 8);
        EditText password =
                field(
                        "输入 PrintDock 密码",
                        InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        password.setAutofillHints(View.AUTOFILL_HINT_PASSWORD);
        password.setImeOptions(EditorInfo.IME_ACTION_DONE);
        password.setSaveEnabled(false);
        body.addView(password);
        space(body, 3);
        CheckBox remember = new CheckBox(this);
        remember.setMinHeight(dp(48));
        remember.setText("在这台手机上记住密码");
        remember.setTextSize(14);
        remember.setTextColor(MUTED);
        body.addView(remember);
        space(body, 6);
        TextView submit =
                button(
                        "连接工作台",
                        true,
                        v ->
                                connect(
                                        address.getText().toString(),
                                        password.getText().toString(),
                                        remember.isChecked()));
        body.addView(submit, FILL, dp(52));
        password.setOnEditorActionListener(
                (v, action, event) ->
                        action == EditorInfo.IME_ACTION_DONE && submit.performClick());
        space(body, 12);
        loginStatus = label("连接信息可在电脑托盘菜单「查看网页登录信息」中找到。请只使用可信的服务器。", 13, MUTED, false);
        body.addView(loginStatus);
        space(body, 25);
        body.addView(button("先逛模型网站", false, v -> catalog(null)), FILL, dp(50));
        layout.addView(
                body,
                Math.min(dp(454), getResources().getDisplayMetrics().widthPixels - dp(48)),
                WRAP);
        scroll.addView(layout, FILL, WRAP);
        grow(root, scroll);
        appear(body);
    }

    private void connect(String url, String password, boolean remember) {
        if (busy()) return;
        if (url.trim().isEmpty() || password.isEmpty()) {
            loginStatus.setText("请填写服务器地址和网页登录密码。");
            return;
        }
        hideKeys();
        task(
                "连接打印工作台",
                () -> {
                    Dock session = new Dock(url, password);
                    JSONObject health = session.get("/api/health");
                    if (!health.getBoolean("ok")
                            || !"printer-control".equals(health.getString("app")))
                        throw new Files.Problem("当前地址没有运行 PrintDock");
                    JSONObject dash = session.dashboard();
                    if (remember) vault.store(session.server, password);
                    else vault.address(session.server);
                    return new Object[] {session, dash};
                },
                data -> {
                    api = (Dock) data[0];
                    dashboard = (JSONObject) data[1];
                    root.removeAllViews();
                    content = column();
                    grow(root, content);
                    View divider = new View(this);
                    divider.setBackgroundColor(LINE);
                    root.addView(divider, FILL, dp(1));
                    tab(0);
                    if (pending != null) review();
                    else shared(getIntent());
                });
    }

    void hideKeys() {
        View current = getCurrentFocus();
        if (current != null)
            getSystemService(InputMethodManager.class)
                    .hideSoftInputFromWindow(current.getWindowToken(), 0);
    }

    void logout() {
        closePages();
        vault.clear();
        api = null;
        dashboard = null;
        library = null;
        thumbnails.evictAll();
        onPick = null;
        if (pending != null) {
            pending.file.delete();
            pending = null;
        }
        login();
    }

    boolean managed() {
        return dashboard.optBoolean("paired") || !dashboard.optBoolean("remote", true);
    }

    void nav(int selected) {
        if (root.getChildCount() > 2) root.removeViewAt(2);
        LinearLayout menu = row();
        menu.setPadding(dp(6), dp(6), dp(6), dp(6));
        String[] names = {"设备", "工作台", "找模型", "历史", "我的"};
        int[] icons = {
            R.drawable.ic_printer,
            R.drawable.ic_box,
            R.drawable.ic_search,
            R.drawable.ic_history,
            R.drawable.ic_users
        };
        for (int i = 0; i < names.length; i++) {
            final int n = i;
            boolean active = i == selected;
            TextView t = label(names[i], 12, active ? BLUE : MUTED, active);
            t.setGravity(Gravity.CENTER);
            t.setSelected(active);
            current().iconText(t, icons[i], active ? BLUE : MUTED, 21, true);
            clickable(
                    t,
                    active ? SOFT : WHITE,
                    0,
                    15,
                    v -> {
                        if (n == 2) catalog(null);
                        else tab(n);
                    });
            menu.addView(t, new LinearLayout.LayoutParams(0, dp(56), 1));
        }
        root.addView(menu, FILL, WRAP);
    }

    void tab(int i) {
        if (api == null) return;
        if (i == 2) {
            catalog(null);
            return;
        }
        closePages();
        open(
                switch (i) {
                    case 0 -> new Fleet(this);
                    case 1, 3 -> new Library(this, i);
                    case 4 -> new Account(this);
                    default -> throw new IllegalArgumentException("未知页面");
                });
    }

    Page current() {
        return pages.peek();
    }

    void open(Page page) {
        hideKeys();
        if (current() != null) current().stop();
        pages.push(page);
        present();
    }

    private void present() {
        Page p = current();
        content.removeAllViews();
        grow(content, p.layout);
        nav(p.tab);
        appear(p.layout);
        if (visible) p.start();
    }

    private void pop() {
        Page p = pages.pop();
        p.stop();
        p.dispose();
    }

    void closePages() {
        while (!pages.isEmpty()) pop();
    }

    @Override
    void back() {
        if (pages.size() > 1) {
            pop();
            present();
        } else if (current() != null && current().tab != 0) tab(0);
        else moveTaskToBack(true);
    }

    @Override
    protected void onResume() {
        super.onResume();
        visible = true;
        if (current() != null) current().start();
    }

    @Override
    protected void onPause() {
        visible = false;
        if (current() != null) current().stop();
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        closePages();
        io.shutdownNow();
        super.onDestroy();
    }

    void photo(ImageView view, String path) {
        Dock session = api;
        view.setTag(path);
        Bitmap fromCache = thumbnails.get(path);
        if (fromCache != null) {
            view.clearColorFilter();
            view.setImageBitmap(fromCache);
            return;
        }
        io.execute(
                () -> {
                    try {
                        Bitmap bmp = session.image(path);
                        runOnUiThread(
                                () -> {
                                    if (api != session
                                            || isDestroyed()
                                            || !path.equals(view.getTag())) return;
                                    thumbnails.put(path, bmp);
                                    view.clearColorFilter();
                                    view.setImageBitmap(bmp);
                                    appear(view);
                                });
                    } catch (IOException e) {
                        runOnUiThread(
                                () -> {
                                    if (path.equals(view.getTag()))
                                        view.setContentDescription("预览图不可用");
                                });
                    }
                });
    }

    void pickTrace(Consumer<Uri> cb) {
        onPick = cb;
        pick();
    }

    void catalog(String address) {
        Intent i = new Intent(this, CatalogActivity.class);
        if (api != null) i.putExtra("exclude", Uri.parse(api.server).getHost());
        if (address != null) i.putExtra("address", address);
        startActivityForResult(i, CATALOG);
    }

    void imported(JSONObject f) {
        tab(1);
        open(new Editor(this, f));
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        shared(intent);
    }

    private void shared(Intent intent) {
        if (!Intent.ACTION_SEND.equals(intent.getAction())) return;
        if (intent == getIntent()) setIntent(new Intent());
        if (busy()) {
            notifyUser("请完成当前导入后再分享");
            return;
        }
        if ("text/plain".equals(intent.getType())) {
            String text = intent.getStringExtra(Intent.EXTRA_TEXT);
            if (text != null) {
                java.util.regex.Matcher m =
                        java.util.regex.Pattern.compile("https://[^\\s，。]+").matcher(text);
                if (m.find() && Files.catalog(Uri.parse(m.group()))) {
                    catalog(m.group());
                    return;
                }
            }
        }
        Object stream = intent.getParcelableExtra(Intent.EXTRA_STREAM);
        if (!(stream instanceof Uri u) || !"content".equals(u.getScheme())) {
            error("请选择 3MF、STL、ZIP 或 HTTPS 模型链接。");
            return;
        }
        new AlertDialog.Builder(this)
                .setTitle("接收分享的模型？")
                .setMessage("将先读取文件，确认后再导入工作台。")
                .setPositiveButton("读取", (d, i) -> local(u))
                .setNegativeButton("取消", null)
                .show();
    }

    private void local(Uri u) {
        task("正在读取模型", () -> Files.fromUri(this, u), this::received);
    }

    private void received(Files.Model m) {
        if (m.name.toLowerCase(Locale.ROOT).endsWith(".zip")) {
            task(
                    "正在查找压缩包中的模型",
                    () -> {
                        try (ZipFile zip = new ZipFile(m.file)) {
                            if (zip.size() > 4096) throw new Files.Problem("压缩包中的文件过多");
                            ArrayList<String> entries = new ArrayList<>();
                            for (ZipEntry e : Collections.list(zip.entries())) {
                                String n = e.getName();
                                if (!e.isDirectory()
                                        && !n.startsWith("__MACOSX/")
                                        && Files.model(n)
                                        && e.getSize() > 0
                                        && e.getSize() <= Files.MAX) entries.add(n);
                            }
                            if (entries.isEmpty())
                                throw new Files.Problem("未找到不超过 256 MB 的 3MF 或 STL 模型。");
                            return entries;
                        }
                    },
                    entries ->
                            new AlertDialog.Builder(this)
                                    .setTitle("选择一个模型")
                                    .setItems(
                                            entries.toArray(new String[0]),
                                            (d, i) -> extract(m.file, entries.get(i)))
                                    .setNegativeButton("取消", (d, i) -> m.file.delete())
                                    .setOnCancelListener(d -> m.file.delete())
                                    .show());
        } else {
            if (pending != null) pending.file.delete();
            pending = m;
            if (api == null) {
                loginStatus.setText(getString(R.string.awaiting_login, m.name));
                notifyUser("请先连接工作台");
            } else review();
        }
    }

    private void extract(File archive, String entry) {
        task(
                "正在解压选中的模型",
                () -> {
                    try (ZipFile zip = new ZipFile(archive)) {
                        ZipEntry e = zip.getEntry(entry);
                        try (InputStream in = zip.getInputStream(e)) {
                            String name = Files.clean(entry.substring(entry.lastIndexOf('/') + 1));
                            return new Files.Model(
                                    name, Files.store(this, in, e.getSize(), Files.MAX));
                        }
                    } finally {
                        archive.delete();
                    }
                },
                this::received);
    }

    private void review() {
        Files.Model m = pending;
        new AlertDialog.Builder(this)
                .setTitle("导入到打印工作台")
                .setMessage(
                        m.name
                                + "\n"
                                + android.text.format.Formatter.formatFileSize(
                                        this, m.file.length())
                                + "\n\n仅导入可信来源的模型。文件会经 HTTPS 发送到电脑，导入后可选机、调整参数并预览，不会自动打印。")
                .setPositiveButton(
                        "导入并选机",
                        (d, i) -> {
                            task(
                                    "正在导入并解析模型",
                                    () -> {
                                        JSONObject file = api.importModel(m);
                                        JSONObject lib = api.library();
                                        return new JSONObject[] {file, lib};
                                    },
                                    result -> {
                                        m.file.delete();
                                        pending = null;
                                        library = result[1];
                                        imported(result[0]);
                                    });
                        })
                .setNeutralButton(
                        "另存到手机",
                        (d, i) -> {
                            pending = null;
                            save(m.file, m.name);
                        })
                .setNegativeButton(
                        "取消",
                        (d, i) -> {
                            m.file.delete();
                            pending = null;
                        })
                .setOnCancelListener(
                        d -> {
                            m.file.delete();
                            pending = null;
                        })
                .show();
    }

    @Override
    protected void onActivityResult(int code, int result, Intent data) {
        super.onActivityResult(code, result, data);
        if (code == PICK && onPick != null) {
            Consumer<Uri> consumer = onPick;
            onPick = null;
            if (result == RESULT_OK && data != null && data.getData() != null)
                consumer.accept(data.getData());
            return;
        }
        if (code == CATALOG && result == RESULT_OK && data != null) {
            if (data.getBooleanExtra("pick", false)) {
                pick();
                return;
            }
            String file = data.getStringExtra("file"), name = data.getStringExtra("name");
            if (file == null
                    || !file.matches("dock-[A-Za-z0-9_-]+\\.part")
                    || name == null
                    || !new File(getCacheDir(), file).isFile()) {
                error("未找到已下载的模型，请重新选择。");
                return;
            }
            received(new Files.Model(name, new File(getCacheDir(), file)));
        }
        if (code == PICK && result == RESULT_OK && data != null && data.getData() != null)
            local(data.getData());
    }
}

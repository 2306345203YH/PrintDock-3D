package cn.printdock.mobile;

import android.app.AlertDialog;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.text.InputType;
import android.text.TextUtils;
import android.view.*;
import android.view.inputmethod.EditorInfo;
import android.webkit.*;
import android.widget.*;

import java.io.*;
import java.util.Locale;

// A separate WebView profile: no console cookies, HTTP auth or privileged JavaScript objects.
public final class CatalogActivity extends Screen {
    private static boolean profileReady;
    private WebView web;
    private String consoleHost;

    // Only public model sites use a browser. No JavaScript interface is exposed.
    @android.annotation.SuppressLint("SetJavaScriptEnabled")
    WebView browser() {
        WebView v = new WebView(this);
        WebSettings settings = v.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
        settings.setSafeBrowsingEnabled(true);
        settings.setJavaScriptCanOpenWindowsAutomatically(false);
        settings.setSupportMultipleWindows(false);
        settings.setGeolocationEnabled(false);
        v.setBackgroundColor(WHITE);
        return v;
    }

    void discardWeb() {
        if (web == null) return;
        if (web.getParent() instanceof ViewGroup group) group.removeView(web);
        web.stopLoading();
        web.destroy();
        web = null;
    }

    @Override
    protected void onDestroy() {
        discardWeb();
        super.onDestroy();
    }

    private static final String[][] SITES = {
        {"MakerWorld 中国", "拓竹", "https://makerworld.com.cn/zh", "MW"},
        {"MakerWorld 国际", "拓竹", "https://makerworld.com/zh", "MW"},
        {"Printables", "Prusa", "https://www.printables.com/", "Pr"},
        {"MakerOnline", "纵维立方", "https://www.makeronline.com/", "MO"},
        {"Thingiverse", "UltiMaker", "https://www.thingiverse.com/", "Th"}
    };
    private TextView host;
    private boolean prompt;
    private String current;
    private String lastAddress;

    @Override
    protected void onCreate(Bundle state) {
        if (!profileReady) {
            WebView.setDataDirectorySuffix("model_sites");
            profileReady = true;
        }
        super.onCreate(state);
        String url = getIntent().getStringExtra("address");
        consoleHost = getIntent().getStringExtra("exclude");
        home();
        if (url != null && Files.catalog(Uri.parse(url))) visit(url);
    }

    private void home() {
        discardWeb();
        root.removeAllViews();
        LinearLayout bar = row();
        bar.setPadding(dp(18), dp(10), dp(14), dp(6));
        grow(bar, label("PrintDock", 20, INK, true));
        bar.addView(button("返回工作台", false, v -> finish()));
        root.addView(bar);
        ScrollView scroll = new ScrollView(this);
        LinearLayout list = column();
        list.setPadding(dp(20), dp(18), dp(20), dp(20));
        list.addView(label("找模型", 29, INK, true));
        space(list, 8);
        list.addView(label("在模型页选择下载。拓竹可点「在 Bambu Handy 中打开」右侧箭头，选择下载 3MF。", 14, MUTED, false));
        space(list, 19);
        LinearLayout address = row();
        EditText field =
                field("粘贴模型网页或下载链接", InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        field.setImeOptions(EditorInfo.IME_ACTION_GO);
        grow(address, field);
        address.addView(new Space(this), dp(8), 1);
        TextView visit =
                button(
                        "打开",
                        true,
                        v -> {
                            String text = field.getText().toString().trim();
                            if (!text.contains("://")) text = "https://" + text;
                            if (!Files.catalog(Uri.parse(text))) {
                                field.setError("请输入有效的 HTTPS 地址");
                                return;
                            }
                            visit(text);
                        });
        field.setOnEditorActionListener(
                (v, a, e) -> a == EditorInfo.IME_ACTION_GO && visit.performClick());
        address.addView(visit, dp(74), dp(52));
        list.addView(address);
        space(list, 18);
        if (lastAddress != null) {
            list.addView(
                    button(
                            "继续浏览  ·  " + Uri.parse(lastAddress).getHost(),
                            false,
                            v -> open(lastAddress)));
            space(list, 12);
        }
        for (int i = 0; i < SITES.length; i++) {
            String[] site = SITES[i];
            LinearLayout item = row();
            item.setPadding(dp(13), dp(13), dp(13), dp(13));
            boolean main = i == 0;
            TextView mark = label(site[3], 15, main ? WHITE : BLUE, true);
            mark.setGravity(Gravity.CENTER);
            mark.setBackground(surface(main ? BLUE : SOFT, 0, 13));
            item.addView(mark, dp(46), dp(46));
            LinearLayout info = column();
            info.setPadding(dp(13), 0, dp(4), 0);
            info.addView(label(site[0], 16, INK, true));
            space(info, 4);
            info.addView(
                    label(
                            site[1]
                                    + "  ·  "
                                    + Uri.parse(site[2]).getHost().replaceFirst("^www\\.", ""),
                            12,
                            MUTED,
                            false));
            grow(item, info);
            item.addView(label("浏览", 13, BLUE, true));
            clickable(
                    item,
                    main ? 0xfff3f7ff : WHITE,
                    main ? 0xffc6d8ff : LINE,
                    16,
                    v -> open(site[2]));
            list.addView(item, FILL, WRAP);
            space(list, 10);
        }
        space(list, 6);
        list.addView(button("从手机导入  3MF / STL / ZIP", false, v -> choose()));
        space(list, 14);
        list.addView(label("模型网站独立登录。若网页要求在浏览器下载，请下载后用「分享」发送到 PrintDock。", 13, MUTED, false));
        scroll.addView(list, FILL, WRAP);
        grow(root, scroll);
        appear(list);
    }

    private void choose() {
        setResult(RESULT_OK, new Intent().putExtra("pick", true));
        finish();
    }

    private void visit(String url) {
        String path = Uri.parse(url).getPath();
        if (path != null && (Files.model(path) || path.toLowerCase(Locale.ROOT).endsWith(".zip"))) {
            offer(url, null, null, WebSettings.getDefaultUserAgent(this));
        } else open(url);
    }

    private void open(String address) {
        if (!Files.catalog(Uri.parse(address))) return;
        root.removeAllViews();
        current = address;
        lastAddress = address;
        LinearLayout top = row();
        top.setPadding(dp(9), dp(6), dp(9), dp(6));
        top.addView(button("返回", false, v -> back()));
        host = label(Uri.parse(address).getHost(), 14, INK, true);
        host.setGravity(Gravity.CENTER);
        host.setSingleLine();
        host.setEllipsize(TextUtils.TruncateAt.MIDDLE);
        host.setPadding(dp(8), 0, dp(8), 0);
        grow(top, host);
        top.addView(button("站点", false, v -> home()));
        root.addView(top);
        ProgressBar progress =
                new ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal);
        root.addView(progress, FILL, dp(3));
        TextView hint = label("站点响应较慢，可点下方刷新、切换站点，或从手机导入已下载的文件。", 14, MUTED, false);
        hint.setBackgroundColor(SOFT);
        hint.setPadding(dp(16), dp(12), dp(16), dp(12));
        hint.setVisibility(View.GONE);
        root.addView(hint);
        web = browser();
        grow(root, web);
        web.getSettings().setBuiltInZoomControls(true);
        web.getSettings().setDisplayZoomControls(false);
        web.getSettings().setUseWideViewPort(true);
        web.getSettings().setLoadWithOverviewMode(true);
        web.setWebChromeClient(
                new WebChromeClient() {
                    @Override
                    public void onProgressChanged(WebView view, int p) {
                        progress.setProgress(p);
                        progress.setVisibility(p == 100 ? View.INVISIBLE : View.VISIBLE);
                    }
                });
        web.setWebViewClient(
                new WebViewClient() {
                    @Override
                    public void onPageStarted(WebView v, String url, android.graphics.Bitmap icon) {
                        if (v != web) return;
                        Uri uri = Uri.parse(url);
                        if (!Files.catalog(uri)) {
                            v.stopLoading();
                            return;
                        }
                        host.setText(uri.getHost());
                        current = url;
                        lastAddress = url;
                        hint.setVisibility(View.GONE);
                        v.postDelayed(
                                () -> {
                                    if (v == web && url.equals(current) && v.getProgress() < 60) {
                                        hint.setVisibility(View.VISIBLE);
                                        appear(hint);
                                    }
                                },
                                12000);
                    }

                    @Override
                    public void onPageCommitVisible(WebView v, String url) {
                        hint.setVisibility(View.GONE);
                    }

                    @Override
                    public void onPageFinished(WebView v, String url) {
                        if (web != v || !Files.catalog(Uri.parse(url))) return;
                        hint.setVisibility(View.GONE);
                        CookieManager.getInstance().flush();
                        // Some sites create downloads with URL.createObjectURL; Chromium's
                        // DownloadListener is not guaranteed to receive these clicks.
                        v.evaluateJavascript(
                                "(function(){if(window.__pdLinks)return;window.__pdLinks=true;document.addEventListener('click',e=>{const"
                                    + " a=e.target.closest&&e.target.closest('a[download]');"
                                    + "if(a&&a.href.startsWith('blob:')){e.preventDefault();location.href='printdock-file://blob?url='+encodeURIComponent(a.href)+'&name='+encodeURIComponent(a.download)}},true)})()",
                                null);
                    }

                    @Override
                    public boolean shouldOverrideUrlLoading(WebView v, WebResourceRequest r) {
                        Uri u = r.getUrl();
                        String scheme = u.getScheme();
                        if (Files.catalog(u)) return false;
                        if (!r.isForMainFrame()) return true;
                        if ("printdock-file".equals(scheme) && "blob".equals(u.getHost())) {
                            String src = u.getQueryParameter("url"),
                                    name = u.getQueryParameter("name");
                            if (src != null && src.startsWith("blob:") && name != null)
                                offer(
                                        src,
                                        "filename*=UTF-8''" + Uri.encode(name),
                                        null,
                                        v.getSettings().getUserAgentString());
                        } else if (("bambustudio".equals(scheme)
                                        || "orcaslicer".equals(scheme)
                                        || "bambustudioopen".equals(scheme))
                                && u.isHierarchical()) {
                            String file = u.getQueryParameter("file");
                            if (file != null && Files.catalog(Uri.parse(file)))
                                offer(
                                        file,
                                        null,
                                        "model/3mf",
                                        v.getSettings().getUserAgentString());
                            else notifyUser("请在模型页选择「下载 3MF」或 STL 文件。");
                        } else if ("blob".equals(scheme)) {
                            offer(u.toString(), null, null, v.getSettings().getUserAgentString());
                        } else if (r.hasGesture()) notifyUser("请在模型页选择下载文件，或用系统浏览器打开。");
                        return true;
                    }

                    @Override
                    public WebResourceResponse shouldInterceptRequest(
                            WebView v, WebResourceRequest r) {
                        if (consoleHost != null
                                && consoleHost.equalsIgnoreCase(r.getUrl().getHost()))
                            return new WebResourceResponse(
                                    "text/plain", "utf-8", new ByteArrayInputStream(new byte[0]));
                        return null;
                    }

                    @Override
                    public void onReceivedError(
                            WebView v, WebResourceRequest r, WebResourceError err) {
                        if (r.isForMainFrame() && v == web) notifyUser("网站加载失败，请刷新或用系统浏览器打开。");
                    }
                });
        web.setDownloadListener((url, ua, disp, mime, size) -> offer(url, disp, mime, ua));
        LinearLayout tools = row();
        tools.setPadding(dp(9), dp(7), dp(9), dp(7));
        grow(tools, button("刷新", false, v -> web.reload()));
        tools.addView(new Space(this), dp(6), 1);
        grow(
                tools,
                button(
                        "浏览器打开",
                        false,
                        v -> {
                            String url = web.getUrl();
                            if (url == null || !Files.catalog(Uri.parse(url))) url = current;
                            try {
                                startActivity(
                                        new Intent(Intent.ACTION_VIEW, Uri.parse(url))
                                                .addCategory(Intent.CATEGORY_BROWSABLE));
                            } catch (android.content.ActivityNotFoundException e) {
                                notifyUser("没有可用的浏览器。");
                            }
                        }));
        tools.addView(new Space(this), dp(6), 1);
        grow(tools, button("手机文件", true, v -> choose()));
        root.addView(tools);
        web.loadUrl(address);
    }

    private void offer(String url, String disposition, String type, String ua) {
        if (prompt || busy() || isFinishing()) return;
        boolean blob = url.startsWith("blob:");
        Uri src = Uri.parse(blob ? url.substring(5) : url);
        if (!Files.catalog(src)
                || blob
                        && (web == null
                                || !src.getEncodedAuthority()
                                        .equals(Uri.parse(current).getEncodedAuthority()))) {
            notifyUser("此链接不能直接下载，请从网站选择模型文件。");
            return;
        }
        String name;
        try {
            name = Files.filename(url, disposition, type);
        } catch (Files.Problem problem) {
            error(problem.getMessage());
            return;
        }
        prompt = true;
        AlertDialog dialog =
                new AlertDialog.Builder(this)
                        .setTitle("下载模型")
                        .setMessage(
                                name
                                        + "\n"
                                        + src.getHost()
                                        + "\n\n支持 3MF、STL 及包含模型的 ZIP 文件，单个文件最大 256 MB。")
                        .setPositiveButton("导入工作台", (d, i) -> fetch(url, name, ua, true))
                        .setNeutralButton("保存到手机", (d, i) -> fetch(url, name, ua, false))
                        .setNegativeButton("取消", null)
                        .create();
        dialog.setOnDismissListener(d -> prompt = false);
        dialog.show();
    }

    private void fetch(String url, String name, String ua, boolean send) {
        String page = current;
        task(
                "正在下载模型",
                () ->
                        url.startsWith("blob:")
                                ? new Files.Model(name, blob(url))
                                : Files.download(this, url, name, ua, page, consoleHost),
                m -> {
                    if (!send) {
                        save(m.file, m.name);
                        return;
                    }
                    if (!Files.model(m.name) && !m.name.toLowerCase(Locale.ROOT).endsWith(".zip")) {
                        m.file.delete();
                        error("未识别到模型格式，请在网站上选择具体的 3MF、STL 或 ZIP 文件。");
                        return;
                    }
                    setResult(
                            RESULT_OK,
                            new Intent()
                                    .putExtra("file", m.file.getName())
                                    .putExtra("name", m.name));
                    finish();
                });
    }

    // Read only the user-approved in-page Blob, in bounded pieces. Nothing is exposed to page JS.
    private String pageValue(String js) throws Exception {
        java.util.concurrent.CompletableFuture<String> result =
                new java.util.concurrent.CompletableFuture<>();
        runOnUiThread(
                () -> {
                    if (web == null) result.complete("null");
                    else web.evaluateJavascript(js, result::complete);
                });
        return result.get(10, java.util.concurrent.TimeUnit.SECONDS);
    }

    private File blob(String url) throws Exception {
        String key = "window.__dock" + java.util.UUID.randomUUID().toString().replace("-", "");
        pageValue(
                "(()=>{const x="
                        + key
                        + "={};fetch("
                        + org.json.JSONObject.quote(url)
                        + ").then(r=>r.blob()).then(b=>{x.b=b;x.size=b.size}).catch(()=>x.size=-1)})()");
        File file = File.createTempFile("dock-", ".part", getCacheDir());
        boolean done = false;
        try (FileOutputStream stream = new FileOutputStream(file)) {
            String size = awaitValue(key, "size");
            long total = Long.parseLong(size);
            if (total < 1 || total > Files.MAX) throw new Files.Problem("网页文件无效、已过期或超过 256 MB。");
            for (long i = 0; i < total; i += 196608) {
                long end = Math.min(total, i + 196608);
                pageValue(
                        "(()=>{const x="
                                + key
                                + ";delete x.part;const r=new"
                                + " FileReader();r.onload=()=>x.part=r.result.split(',')[1];r.onerror=()=>x.part='';r.readAsDataURL(x.b.slice("
                                + i
                                + ","
                                + end
                                + "))})()");
                String encoded = awaitValue(key, "part");
                byte[] bytes =
                        android.util.Base64.decode(
                                encoded.substring(1, encoded.length() - 1),
                                android.util.Base64.DEFAULT);
                if (bytes.length != end - i) throw new Files.Problem("网页下载不完整，请重新下载。");
                stream.write(bytes);
            }
            done = true;
            return file;
        } finally {
            if (!done) file.delete();
            runOnUiThread(
                    () -> {
                        if (web != null) web.evaluateJavascript("delete " + key, null);
                    });
        }
    }

    private String awaitValue(String key, String prop) throws Exception {
        long until = android.os.SystemClock.elapsedRealtime() + 15000;
        while (android.os.SystemClock.elapsedRealtime() < until) {
            String value = pageValue(key + "?." + prop);
            if (value != null && !value.equals("null")) return value;
            Thread.sleep(25);
        }
        throw new Files.Problem("页面下载超时，请用系统浏览器保存文件。");
    }

    @Override
    void back() {
        if (web == null) finish();
        else if (web.canGoBack()) web.goBack();
        else home();
    }
}

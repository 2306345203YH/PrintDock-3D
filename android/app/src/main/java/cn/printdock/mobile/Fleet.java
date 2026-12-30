package cn.printdock.mobile;

import static cn.printdock.mobile.Data.*;
import static cn.printdock.mobile.Screen.*;

import android.graphics.*;
import android.view.*;
import android.widget.*;

import org.json.*;

import java.util.*;

final class Fleet extends Page {
    private String group = "online", query = "";
    private final LinearLayout results, stats, filters;
    private final TextView warning;
    private String account;
    private boolean first = true;

    Fleet(MainActivity a) {
        super(a, "打印机", 0, true);
        tool(R.drawable.ic_search, "搜索设备", this::search);
        tool(R.drawable.ic_refresh_cw, "刷新状态", this::refresh);
        if (a.managed()) tool(R.drawable.ic_plus, "接入设备", () -> a.open(new ConnectPage(a)));
        warning = text("", 14, RED, false);
        body.addView(warning);
        stats = a.row();
        stats.setBackground(a.surface(WHITE, LINE, 18));
        pad(stats, 5, 10);
        body.addView(stats);
        a.space(body, 11);
        HorizontalScrollView scroll = new HorizontalScrollView(a);
        scroll.setHorizontalScrollBarEnabled(false);
        filters = a.row();
        scroll.addView(filters);
        body.addView(scroll);
        a.space(body, 11);
        results = a.column();
        body.addView(results);
        render();
    }

    private void search() {
        LinearLayout panel = a.column();
        pad(panel, 20, 4);
        EditText input = a.field("名称、机型或序列号末四位", 1);
        input.setText(query);
        panel.addView(input);
        List<JSONObject> accounts = list(a.dashboard, "accounts");
        List<String> names = new ArrayList<>();
        names.add("全部账号");
        for (JSONObject item : accounts) names.add(req(item, "email"));
        Spinner choices = new Spinner(a);
        if (!accounts.isEmpty()) {
            ArrayAdapter<String> adapter =
                    new ArrayAdapter<>(a, android.R.layout.simple_spinner_dropdown_item, names);
            choices.setAdapter(adapter);
            choices.setMinimumHeight(dp(48));
            panel.addView(choices);
            if (account != null)
                choices.setSelection(accounts.indexOf(find(accounts, account)) + 1);
        }
        new android.app.AlertDialog.Builder(a)
                .setTitle("筛选设备")
                .setView(panel)
                .setNegativeButton("取消", null)
                .setNeutralButton(
                        "清除",
                        (d, i) -> {
                            query = "";
                            account = null;
                            render();
                        })
                .setPositiveButton(
                        "应用",
                        (d, i) -> {
                            query = value(input).toLowerCase(Locale.ROOT);
                            int pos = choices.getSelectedItemPosition();
                            account = pos > 0 ? req(accounts.get(pos - 1), "id") : null;
                            render();
                        })
                .show();
    }

    @Override
    void activated() {
        if (first) {
            first = false;
            delayed(this::refresh, 4500);
        } else refresh();
    }

    private void refresh() {
        fetch(
                api::dashboard,
                d -> {
                    if (a.dashboard.optBoolean("paired") && !d.optBoolean("paired")) {
                        a.dashboard = d;
                        a.tab(0);
                        a.notifyUser("手机管理授权已结束");
                        return;
                    }
                    a.dashboard = d;
                    render();
                    delayed(this::refresh, 9000);
                },
                e -> {
                    stats.removeAllViews();
                    results.removeAllViews();
                    filters.removeAllViews();
                    warning.setVisibility(View.VISIBLE);
                    warning.setText(e);
                    action(results, "重新连接", false, this::refresh);
                    delayed(this::refresh, 15000);
                });
    }

    private void render() {
        int y = scroll.getScrollY();
        warning.setVisibility(View.GONE);
        stats.removeAllViews();
        results.removeAllViews();
        filters.removeAllViews();
        String[] order = {
            "online", "busy", "ready", "occupied", "attention", "checking", "manual", "offline"
        };
        List<JSONObject> matching = new ArrayList<>();
        Map<String, Integer> counts = new HashMap<>();
        for (String key : order) counts.put(key, 0);
        for (JSONObject p : list(a.dashboard, "printers")) {
            if (!(printerName(p) + p.optString("model")).toLowerCase(Locale.ROOT).contains(query))
                continue;
            if (account != null) {
                JSONArray ids = p.optJSONArray("account_ids");
                boolean found = false;
                if (ids != null)
                    for (int i = 0; i < ids.length(); i++)
                        if (ids.optString(i).equals(account)) found = true;
                if (!found) continue;
            }
            String code = status(p);
            if (online(p)) counts.merge("online", 1, Integer::sum);
            counts.merge(code, 1, Integer::sum);
            if (group.equals(code) || group.equals("online") && online(p)) matching.add(p);
        }
        for (String key : new String[] {"online", "busy", "ready", "occupied"}) {
            LinearLayout stat = a.column();
            stat.setGravity(Gravity.CENTER);
            TextView count =
                    text(
                            counts.get(key).toString(),
                            24,
                            key.equals("online") ? INK : tint(key),
                            true);
            TextView caption = small(key.equals("online") ? "在线设备" : stateName(key));
            count.setGravity(Gravity.CENTER);
            caption.setGravity(Gravity.CENTER);
            stat.addView(count);
            stat.addView(caption);
            a.clickable(
                    stat,
                    WHITE,
                    0,
                    12,
                    v -> {
                        group = key;
                        render();
                    });
            a.grow(stats, stat);
        }
        for (String key : order) {
            if (counts.get(key) == 0
                    && !group.equals(key)
                    && !key.equals("online")
                    && !key.equals("offline")) continue;
            boolean active = key.equals(group);
            String name = key.equals("online") ? "全部在线" : stateName(key);
            TextView pill = text(name + " " + counts.get(key), 13, active ? WHITE : MUTED, true);
            pad(pill, 13, 7);
            pill.setGravity(Gravity.CENTER);
            pill.setSelected(active);
            a.clickable(
                    pill,
                    active ? BLUE : WHITE,
                    active ? 0 : LINE,
                    22,
                    v -> {
                        group = key;
                        render();
                        a.appear(results);
                    });
            filters.addView(pill);
            gap(filters, 7);
        }
        if (!query.isEmpty() || account != null)
            action(
                    results,
                    "清除搜索与账号筛选",
                    false,
                    () -> {
                        query = "";
                        account = null;
                        render();
                    });
        if (matching.isEmpty()) {
            LinearLayout box = card(results);
            label(box, "没有匹配的设备");
            desc(box, "请检查电脑端连接，或切换上方状态筛选。");
            if (!a.managed()) action(box, "手机管理授权", false, () -> a.tab(4));
            return;
        }
        matching.sort(Comparator.comparingInt(p -> Arrays.asList(order).indexOf(status(p))));
        for (JSONObject p : matching) device(p);
        scroll.post(() -> scroll.scrollTo(0, y));
    }

    private void device(JSONObject p) {
        LinearLayout box = card(results);
        String state = req(p, "state"), code = status(p);
        LinearLayout head = a.row();
        ImageView glyph = icon(R.drawable.ic_printer, "设备", BLUE, null);
        glyph.setBackground(a.surface(SOFT, 0, 13));
        head.addView(glyph);
        gap(head, 11);
        LinearLayout info = a.column();
        label(info, req(p, "name"));
        a.space(info, 3);
        String model = optional(p, "model");
        info.addView(
                small(
                        join(
                                req(p, "name").equals(model) ? null : model,
                                optional(p, "serial_masked"))));
        a.grow(head, info);
        gap(head, 4);
        head.addView(badge(stateName(code), tint(code)));
        a.clickable(head, WHITE, 0, 8, v -> a.open(new DevicePage(a, p)));
        box.addView(head);
        if (!online(p)) {
            desc(box, join("等待设备连接", optional(p, "connection_error")));
            return;
        }
        String reason = optional(p, "availability_reason");
        if (code.equals("busy") && p.optInt("total_layers") > 0) {
            a.space(box, 15);
            LinearLayout line = a.row();
            a.grow(
                    line,
                    text(
                            stateName(state)
                                    + "   "
                                    + integer(p, "current_layer")
                                    + " / "
                                    + integer(p, "total_layers")
                                    + " 层",
                            14,
                            INK,
                            true));
            line.addView(text(Math.round(p.optDouble("progress")) + "%", 15, BLUE, true));
            box.addView(line);
            ProgressBar progress =
                    new ProgressBar(a, null, android.R.attr.progressBarStyleHorizontal);
            progress.setProgress((int) Math.round(p.optDouble("progress")));
            box.addView(progress, FILL, dp(14));
        } else if (reason != null) desc(box, reason);
        desc(
                box,
                join(
                        code.equals("busy") ? null : stateName(state),
                        temp(p, "nozzle_temp", "喷嘴"),
                        temp(p, "bed_temp", "热床")));
        if (supported(p)) {
            a.space(box, 10);
            LinearLayout actions = a.row();
            box.addView(actions);
            shortcut(actions, "画面", R.drawable.ic_camera, () -> a.open(new CameraPage(a, p, 0)));
            shortcut(actions, "机内文件", R.drawable.ic_folder_open, () -> a.open(new Storage(a, p)));
            shortcut(
                    actions,
                    "3D 进度",
                    R.drawable.ic_layers,
                    () -> a.open(new PreviewPage(a, 0, route(p) + "/toolpath", req(p, "name"), p)));
        }
    }

    private void shortcut(LinearLayout row, String text, int icon, Runnable click) {
        if (row.getChildCount() > 0) gap(row, 6);
        LinearLayout group = a.row();
        group.setGravity(Gravity.CENTER);
        TextView t = text(text, 13, BLUE, true);
        t.setGravity(Gravity.CENTER);
        if (a.getResources().getConfiguration().screenWidthDp >= 370)
            iconText(t, icon, BLUE, 16, false);
        group.addView(t, WRAP, WRAP);
        a.clickable(group, SOFT, 0, 11, v -> click.run());
        a.grow(row, group);
    }

    static boolean supported(JSONObject p) {
        return "anycubic".equals(p.optString("adapter"))
                || U1.equals(p.optString("model"))
                || ("bambu".equals(p.optString("adapter")) && optional(p, "host") != null);
    }

    static String temp(JSONObject p, String key, String title) {
        return p.isNull(key) ? null : title + " " + Math.round(p.optDouble(key)) + "°C";
    }
}

final class DevicePage extends Page {
    private JSONObject device;

    DevicePage(MainActivity a, JSONObject p) {
        super(a, "设备详情", 0, false);
        device = p;
        tool(R.drawable.ic_refresh_cw, "刷新", this::activated);
    }

    @Override
    void activated() {
        fetch(
                api::dashboard,
                d -> {
                    a.dashboard = d;
                    JSONObject p = find(list(d, "printers"), req(device, "id"));
                    if (p == null) {
                        a.back();
                        return;
                    }
                    device = p;
                    render();
                    delayed(this::activated, 8000);
                },
                e -> failed(e, this::activated));
    }

    private void render() {
        clear();
        JSONObject p = device;
        String state = req(p, "state");
        LinearLayout card = card();
        label(card, printerName(p));
        desc(card, join(optional(p, "model"), optional(p, "firmware"), optional(p, "host")));
        desc(card, join(stateName(status(p)), stateName(state), stamp(optional(p, "last_seen"))));
        desc(card, optional(p, "availability_reason"));
        desc(card, optional(p, "connection_error"));
        desc(
                card,
                join(
                        Fleet.temp(p, "nozzle_temp", "喷嘴"),
                        Fleet.temp(p, "nozzle_target", "目标"),
                        Fleet.temp(p, "bed_temp", "热床"),
                        Fleet.temp(p, "bed_target", "目标")));
        int slot = 0;
        for (JSONObject t : list(p, "tools"))
            desc(
                    card,
                    join(
                            "T" + slot++,
                            Fleet.temp(t, "temperature", "当前"),
                            Fleet.temp(t, "target", "目标")));
        if (online(p) && Fleet.supported(p)) {
            LinearLayout controls = card();
            link(
                    controls,
                    R.drawable.ic_camera,
                    "检查盘面",
                    optional(p.optJSONObject("bed_check"), "message"),
                    () -> a.open(new CameraPage(a, p, 0)));
            link(
                    controls,
                    R.drawable.ic_folder_open,
                    "机内文件",
                    null,
                    () -> a.open(new Storage(a, p)));
            link(
                    controls,
                    R.drawable.ic_layers,
                    "3D 进度",
                    null,
                    () -> a.open(new PreviewPage(a, 0, route(p) + "/toolpath", req(p, "name"), p)));
        }
        if (online(p)
                && p.optBoolean("firmware_control")
                && (!"bambu".equals(p.optString("adapter")) || optional(p, "host") != null)) {
            LinearLayout controls = card();
            if ("bambu".equals(p.optString("adapter")))
                action(
                        controls,
                        "打开仓内灯",
                        false,
                        () -> confirm("打开仓内灯", printerName(p), "开灯", () -> command("light")));
            if (state.equals("running") || state.startsWith("pause") || state.equals("prepare")) {
                boolean paused = state.startsWith("pause");
                if (!state.equals("prepare"))
                    action(
                            controls,
                            paused ? "继续打印" : "暂停打印",
                            false,
                            () ->
                                    confirm(
                                            paused ? "继续打印" : "暂停打印",
                                            printerName(p),
                                            "确认",
                                            () -> command(paused ? "resume" : "pause")));
                action(
                                controls,
                                "停止打印",
                                false,
                                () ->
                                        confirm(
                                                "停止当前任务？",
                                                printerName(p) + " 的当前打印将中断。",
                                                "停止打印",
                                                () -> command("stop")))
                        .setTextColor(RED);
            }
        }
        if (a.managed()) {
            if ("bambu".equals(p.optString("adapter")) && optional(p, "host") == null)
                action(body, "绑定局域网地址", false, () -> a.open(new ConnectPage(a, p)));
            action(
                            body,
                            "移除设备",
                            false,
                            () ->
                                    confirm(
                                            "移除本机连接？",
                                            printerName(p) + " 的连接凭据将被删除。",
                                            "移除",
                                            () ->
                                                    a.task(
                                                            "正在移除",
                                                            () ->
                                                                    api.call(
                                                                            route(p), "DELETE",
                                                                            null),
                                                            x -> a.back())))
                    .setTextColor(RED);
        }
    }

    private void command(String kind) {
        JSONObject p = device;
        a.task(
                "正在请求设备",
                () ->
                        kind.equals("light")
                                ? api.post(route(p) + "/light", obj("on", true))
                                : api.post(route(p) + "/command", obj("command", kind)),
                result -> {
                    a.notifyUser("命令已提交，请核对机器状态");
                    activated();
                });
    }
}

final class CameraPage extends Page {
    private final JSONObject printer;
    private final String path;
    private String check;
    private boolean initial = true;

    CameraPage(MainActivity a, JSONObject p, int tab) {
        super(a, "盘面检查", tab, false);
        printer = p;
        path = route(p) + "/camera";
        tool(R.drawable.ic_refresh_cw, "重新拍摄", () -> load(true));
    }

    @Override
    void activated() {
        load(false);
    }

    private void load(boolean capture) {
        if (capture || initial) {
            check = null;
            loading(capture ? "正在重新拍摄" : "正在读取检查结果");
        }
        boolean first = initial;
        initial = false;
        fetch(
                () -> {
                    JSONObject r = capture ? api.post(path, obj()) : api.get(path);
                    if (first && "expired".equals(r.optString("status"))) r = api.post(path, obj());
                    return r;
                },
                r -> {
                    String status = req(r, "status"), key = optional(r, "check_id");
                    if (check != null && !check.equals(key)) {
                        failed(
                                "检查结果已更新，请重新读取",
                                () -> {
                                    check = null;
                                    load(false);
                                });
                        return;
                    }
                    check = key;
                    clear();
                    LinearLayout box = card();
                    label(box, printerName(printer));
                    desc(box, join(stamp(optional(r, "captured_at")), optional(r, "message")));
                    if ("used".equals(r.optString("lighting"))) desc(box, "已补光重拍并恢复灯光");
                    String id = optional(r, "frame_id");
                    if (id != null && !status.equals("expired")) {
                        a.space(box, 10);
                        ImageView image = new ImageView(a);
                        image.setContentDescription("当前检查画面");
                        image.setAdjustViewBounds(true);
                        image.setMinimumHeight(dp(158));
                        image.setBackground(a.surface(BG, 0, 8));
                        box.addView(image, FILL, WRAP);
                        a.io.execute(
                                () -> {
                                    try {
                                        Bitmap b =
                                                api.image(path + "/" + android.net.Uri.encode(id));
                                        a.runOnUiThread(
                                                () -> {
                                                    if (active() && Objects.equals(check, key))
                                                        image.setImageBitmap(b);
                                                });
                                    } catch (java.io.IOException e) {
                                        a.runOnUiThread(
                                                () -> {
                                                    if (active() && image.isAttachedToWindow())
                                                        desc(box, "画面不可用，请重新拍摄。");
                                                });
                                    }
                                });
                    }
                    if (status.equals("capturing") || status.equals("checking")) {
                        desc(box, "正在检查，请稍候");
                        delayed(() -> load(false), 1500);
                        return;
                    }
                    action(box, "重新拍摄", false, () -> load(true));
                    if (key != null
                            && (status.equals("uncertain") || status.equals("unavailable"))) {
                        notice("相机无法确认时，请先到机旁检查整块打印板，取走全部打印件和残料，确认打印板已正确装回。");
                        action(
                                body,
                                "手动确认清盘",
                                true,
                                () ->
                                        confirm(
                                                "确认已到机旁检查？",
                                                printerName(printer) + " 的盘面已经清空。确认仅 5 分钟内一次有效。",
                                                "确认已清盘",
                                                () ->
                                                        a.task(
                                                                "正在核对清盘状态",
                                                                () ->
                                                                        api.post(
                                                                                path + "/confirm",
                                                                                obj(
                                                                                        "confirm",
                                                                                        true,
                                                                                        "check_id",
                                                                                        key)),
                                                                result -> {
                                                                    a.notifyUser("已手动确认清盘");
                                                                    a.back();
                                                                })));
                    }
                    if (!status.equals("expired"))
                        delayed(
                                () -> {
                                    check = null;
                                    load(false);
                                },
                                12000);
                },
                err -> failed(err, () -> load(true)));
    }
}

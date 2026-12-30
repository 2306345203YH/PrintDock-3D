package cn.printdock.mobile;

import static cn.printdock.mobile.Data.*;
import static cn.printdock.mobile.Screen.*;

import android.text.InputType;
import android.view.*;
import android.widget.*;

import org.json.*;

import java.util.*;

final class Library extends Page {
    private final boolean history;
    private final LinearLayout rows;
    private String query = "";
    private int limit = 25;

    Library(MainActivity a, int tab) {
        super(a, tab == 3 ? "打印历史" : "模型工作台", tab, true);
        history = tab == 3;
        tool(R.drawable.ic_refresh_cw, "刷新文件", this::load);
        if (!history) {
            tool(R.drawable.ic_upload, "导入文件", a::pick);
            LinearLayout action = a.row();
            body.addView(action);
            TextView online = btn("找模型", true, () -> a.catalog(null));
            iconText(online, R.drawable.ic_search, WHITE, 18, false);
            a.grow(action, online);
            gap(action, 9);
            TextView local = btn("手机文件", false, a::pick);
            iconText(local, R.drawable.ic_folder_open, BLUE, 18, false);
            a.grow(action, local);
            if (a.managed()) action(body, "导入 Studio 最近项目", false, this::recent);
            a.space(body, 12);
        }
        EditText q = a.field(history ? "搜索任务、设备或机型" : "搜索工程或机型", InputType.TYPE_CLASS_TEXT);
        body.addView(q);
        a.space(body, 12);
        rows = a.column();
        body.addView(rows);
        change(
                q,
                s -> {
                    query = s.trim().toLowerCase(Locale.ROOT);
                    limit = 25;
                    render();
                });
    }

    @Override
    void activated() {
        if (a.library != null) render();
        load();
    }

    private void load() {
        if (a.library == null) {
            rows.removeAllViews();
            desc(rows, "正在读取电脑上的文件…");
        }
        fetch(
                () -> new JSONObject[] {api.library(), api.dashboard()},
                data -> {
                    a.library = data[0];
                    a.dashboard = data[1];
                    render();
                    if (history) delayed(this::load, 17000);
                },
                err -> {
                    rows.removeAllViews();
                    desc(rows, err);
                    action(rows, "重试", false, this::load);
                });
    }

    private void render() {
        rows.removeAllViews();
        if (a.library == null) return;
        List<JSONObject> items = list(a.library, history ? "jobs" : "files");
        int count = 0;
        for (JSONObject item : items) {
            if (!join(req(item, "name"), optional(item, "machine"), optional(item, "printer_name"))
                    .toLowerCase(Locale.ROOT)
                    .contains(query)) continue;
            if (++count > limit) continue;
            LinearLayout card = card(rows);
            LinearLayout line = a.row();
            card.addView(line);
            JSONObject f =
                    history ? find(list(a.library, "files"), item.optString("output_id")) : item;
            ImageView image =
                    icon(history ? R.drawable.ic_history : R.drawable.ic_box, "预览", BLUE, null);
            image.setScaleType(ImageView.ScaleType.CENTER);
            image.setBackground(a.surface(SOFT, 0, 11));
            pad(image, 5, 5);
            line.addView(image, dp(58), dp(58));
            if (f != null
                    && f.optJSONArray("plates") != null
                    && f.optJSONArray("plates").length() > 0) {
                JSONObject plate = f.optJSONArray("plates").optJSONObject(0);
                if (plate != null && plate.optBoolean("thumbnail")) {
                    image.setScaleType(ImageView.ScaleType.FIT_CENTER);
                    a.photo(image, file(f) + "/plates/1.png");
                }
            }
            gap(line, 12);
            LinearLayout info = a.column();
            a.grow(line, info);
            TextView name = label(info, req(item, "name"));
            name.setMaxLines(2);
            name.setEllipsize(android.text.TextUtils.TruncateAt.END);
            desc(
                    info,
                    history
                            ? join(optional(item, "machine"), stamp(optional(item, "created_at")))
                            : join(
                                    optional(item, "machine"),
                                    list(item, "plates").size() + " 盘",
                                    optional(item, "material")));
            if (history) {
                String status = req(item, "status");
                a.space(card, 10);
                LinearLayout meta = a.row();
                meta.addView(badge(status, tint(status)));
                gap(meta, 8);
                a.grow(
                        meta,
                        small(
                                join(
                                        optional(item, "printer_name"),
                                        optional(item, "print_material"))));
                card.addView(meta);
            } else
                line.addView(
                        icon(R.drawable.ic_chevron_right, "打开工程", MUTED, null), dp(22), dp(36));
            a.clickable(
                    card,
                    WHITE,
                    LINE,
                    17,
                    v -> a.open(history ? new JobPage(a, item, tab) : new Editor(a, item)));
        }
        if (count > limit)
            action(
                    rows,
                    "加载更多  ·  余 " + (count - limit) + " 项",
                    false,
                    () -> {
                        limit += 25;
                        render();
                    });
        if (count == 0) {
            LinearLayout empty = card(rows);
            label(empty, query.isEmpty() ? (history ? "还没有打印任务" : "文件库还是空的") : "没有匹配的结果");
            if (query.isEmpty())
                desc(empty, history ? "切片后可在这里查看参数和打印状态。" : "可从模型网站、手机或其他应用导入 3MF、STL 和 ZIP 文件。");
        }
    }

    private void recent() {
        a.task(
                "正在读取最近项目",
                () -> api.array("/api/library/recent"),
                array -> {
                    List<JSONObject> items = list(array);
                    ArrayList<String> names = new ArrayList<>();
                    for (JSONObject f : items) names.add(req(f, "name"));
                    choose(
                            "从电脑导入工程",
                            names,
                            i ->
                                    a.task(
                                            "正在导入",
                                            () -> {
                                                JSONObject item =
                                                        api.post(
                                                                "/api/library/recent/"
                                                                        + android.net.Uri.encode(
                                                                                req(
                                                                                        items.get(
                                                                                                i),
                                                                                        "id")),
                                                                obj());
                                                a.library = api.library();
                                                return item;
                                            },
                                            a::imported));
                });
    }
}

final class JobPage extends Page {
    private final JSONObject j;

    JobPage(MainActivity a, JSONObject j, int tab) {
        super(a, "任务详情", tab, false);
        this.j = j;
        render();
    }

    private void render() {
        LinearLayout info = card();
        label(info, req(j, "name"));
        desc(info, summary(j));
        String status = req(j, "status");
        a.space(info, 10);
        info.addView(badge(status, tint(status)));
        desc(
                info,
                join(
                        optional(j, "printer_name"),
                        stamp(optional(j, "created_at")),
                        optional(j, "message")));
        notice(optional(j, "error"));
        notice(optional(j, "warning"));
        if (j.optBoolean("storage")) {
            desc(info, "机内文件重打记录");
            return;
        }
        JSONObject generated = find(list(a.library, "files"), j.optString("output_id"));
        JSONObject src = find(list(a.library, "files"), j.optString("file_id"));
        LinearLayout settings = card();
        label(settings, "参数快照");
        desc(
                settings,
                join(
                        optional(j, "preset_name"),
                        optional(j, "nozzle") + " mm",
                        j.isNull("bed_type") ? null : bed(req(j, "bed_type"))));
        for (JSONObject pick : list(j, "selections"))
            desc(settings, req(pick, "name") + " × " + integer(pick, "copies"));
        for (int i = 0; i < Editor.PARAMS.length; i++) {
            String[] p = Editor.PARAMS[i];
            String v = optional(j.optJSONObject("settings"), p[0]);
            if (v != null) desc(settings, p[1] + "    " + v + " " + p[2]);
        }
        if (j.optBoolean("sliced"))
            action(info, "预览 3D 刀路", false, () -> preview(job(j) + "/toolpath", req(j, "name")));
        LinearLayout actions = card();
        if (src != null)
            link(
                    actions,
                    R.drawable.ic_sliders_horizontal,
                    "从原工程重新切片",
                    null,
                    () -> a.open(new Editor(a, src, j)));
        if (generated != null) {
            link(
                    actions,
                    R.drawable.ic_file_box,
                    "打开生成的工程",
                    null,
                    () -> a.open(new Editor(a, generated)));
            downloadRow(actions, "保存工程到手机", file(generated) + "/download");
        }
        if (j.optBoolean("sliced"))
            downloadRow(
                    actions,
                    j.optBoolean("kx") ? "下载 G-code" : "下载切片",
                    job(j) + (j.optBoolean("kx") ? "/gcode" : "/download"));
        if (status.equals("已切片") && j.optBoolean("printable")) {
            footer();
            action(foot, "选机与发送", true, () -> a.open(new Send(a, j, null)));
        }
    }
}
